//! Signed answers from the attested enclave: the digests its key signs over each API response and
//! stream frame, and the checks a client runs on them. The node signs these digests and clients
//! verify them, so both read one definition. The crate does no IO and needs no runtime, so a browser
//! can build it too.
//!
//! A response digest is keccak-256 over, in order and at fixed widths: `engine.response.v1`, the
//! chain id (u64 big-endian), the vault (20 bytes), the client's challenge (32 bytes), the node's
//! time in milliseconds (u64 BE), the log head's seq (u64 BE), the status (u16 BE), the request
//! hash (SHA-256 of the method, a zero byte, and the path and query), SHA-256 of the request body,
//! and SHA-256 of the response body as sent. A frame digest is keccak-256 over `engine.frame.v1`,
//! the chain id, the vault, the connection's challenge, the request hash of the `GET` that opened
//! the connection, the previous frame's digest (32 zero bytes for the first), the frame's place `n`
//! on its connection (u64 BE), the node's time (u64 BE), and SHA-256 of the message. No other digest
//! the enclave key signs starts with either tag. An ECDSA signature is 65-byte recoverable secp256k1,
//! `r ‖ s ‖ v` with `v` in {27, 28}, written as `0x` hex.
//!
//! A response carries a hybrid signature (`hybrid`): ECDSA in `X-Engine-Signature`, and ML-DSA-65 over
//! `engine.hybrid.v1 ‖ digest` in `X-Engine-Signature-PQ`, and verifies only with both under the
//! enclave's attested address and ML-DSA key. A frame carries ECDSA, and a chain point among them the
//! ML-DSA half too, which covers every frame before it (`frames`).
//!
//! A client binds an answer to its own request with a fresh random challenge: the
//! `X-Engine-Challenge` header of a request, or the `challenge` parameter of a stream connection.
//! It verifies against the challenge, request, and body it sent, never the challenge echoed back,
//! so a recorded or substituted response answers no other request. Each frame chains to the one
//! before it on its connection, so a frame from another connection, even one opened with the same
//! challenge and request, fits nowhere in this one. Without a challenge the node signs a response
//! under 32 zero bytes: the answer still proves where it came from, but not that it is fresh.
//!
//! A signature binds the bytes of a request and its challenge, not one delivery of them: whoever
//! relays the traffic can send the node a copy, and the node answers each copy. A verified refusal
//! of a state-changing request can therefore answer a second copy after the first ran, so a client
//! confirms it with a signed read of the account, under a fresh challenge, before showing it. The
//! node signs the host's clock only while it is within its drift bound of trusted time.
//!
//! Version 2 answers and frames (`history`) also bind the signer epoch, the turn assignment and the released log head,
//! so one that names another history than the published log is evidence against the key that signed it. A client
//! asks for them, and the node answers v1 to a client that does not.
//!
//! A client may also wrap what it sends to the enclave's attested encryption key, and open what the enclave wraps
//! back (`wrap`), so a party that reads the TLS traffic reads neither. The signatures above cover the plaintext, as
//! they do for an answer that is not wrapped.

use sha2::{Digest as _, Sha256};
use sha3::{Digest, Keccak256};

mod frames;
pub use frames::{
    BarePoint, Connection, FRAME_TAG, FRAME_VERSION, FRAME_VERSION_V2, FrameError, FrameVerifier,
    MAX_HEARTBEAT_INTERVAL_MS, PQ_FRAME_BUDGET, PQ_GRACE_MS, PQ_POINT_BYTES, PQ_POINT_FRAMES, PQ_POINT_INTERVAL_MS,
    SignedFrame, frame_digest, frame_digest_of_hash,
};
mod history;
pub use history::{
    EPOCH_HEADER, FRAME_TAG_V2, HISTORY_SEQ_HEADER, Head, POSITION_HEADER, PREFIX_HEADER, RESPONSE_TAG_V2, TURN_HEADER,
    VERSION_2, VERSION_HEADER, VerifiedResponseV2, digest_of_inner, frame_digest_v2, frame_digest_v2_of_hash,
    frame_inner, parse_prefix, prefix_hex, response_digest_v2, response_inner, verify_received_v2, verify_response_v2,
};
mod hybrid;
pub mod pq_blob;
pub mod wrap;
pub use hybrid::{
    HYBRID_TAG, PQ_PUBLIC_KEY_BYTES, PQ_SIGNATURE_BYTES, PqPublicKey, Signer, decode_pq_signature, encode_pq_signature,
    pq_message, verify_ecdsa, verify_hybrid, verify_pq,
};

/// The response digest's domain tag.
pub const RESPONSE_TAG: &[u8] = b"engine.response.v1";
/// The request header that carries the client's challenge, which the signed response echoes.
pub const CHALLENGE_HEADER: &str = "x-engine-challenge";
/// The response header that carries the enclave key's ECDSA signature.
pub const SIGNATURE_HEADER: &str = "x-engine-signature";
/// The response header that carries the enclave key's ML-DSA-65 signature, in base64.
pub const PQ_SIGNATURE_HEADER: &str = "x-engine-signature-pq";
/// The response header that carries the node's time, in milliseconds since the Unix epoch.
pub const TIME_HEADER: &str = "x-engine-time";
/// The response header that carries the log head's seq when the response was made.
pub const SEQ_HEADER: &str = "x-engine-seq";

/// The custody deployment a signature is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Deployment {
    pub chain_id: u64,
    pub vault: [u8; 20],
}

/// What a response signature covers besides the deployment.
#[derive(Clone, Copy, Debug)]
pub struct Response<'a> {
    pub challenge: [u8; 32],
    pub time_ms: u64,
    pub head_seq: u64,
    pub status: u16,
    pub method: &'a str,
    /// The request target as sent: the path, then `?` and the query when there is one.
    pub path_and_query: &'a str,
    /// The request's body as the client sent it; empty when it sent none.
    pub request_body: &'a [u8],
    /// The response body as sent; empty for a `HEAD` request.
    pub body: &'a [u8],
}

/// The request a response answers, as the client sent it.
#[derive(Clone, Copy, Debug)]
pub struct SentRequest<'a> {
    pub method: &'a str,
    pub path_and_query: &'a str,
    /// The request body; empty when it had none.
    pub body: &'a [u8],
}

/// A response as the client received it: its status, the value of each `X-Engine-*` header it
/// carried (`None` when absent), and its body as sent.
#[derive(Clone, Copy, Debug, Default)]
pub struct Received<'a> {
    pub status: u16,
    pub signature: Option<&'a str>,
    pub pq_signature: Option<&'a str>,
    pub time: Option<&'a str>,
    pub seq: Option<&'a str>,
    /// The challenge the response echoes.
    pub challenge: Option<&'a str>,
    /// A v2 answer's `X-Engine-Epoch`, `X-Engine-Turn`, `X-Engine-Position`, `X-Engine-History-Seq` and
    /// `X-Engine-Prefix`; a v1 answer has none.
    pub epoch: Option<&'a str>,
    pub turn: Option<&'a str>,
    pub position: Option<&'a str>,
    pub history_seq: Option<&'a str>,
    pub prefix: Option<&'a str>,
    pub body: &'a [u8],
}

/// What a verified response's signature vouches for besides its body.
#[derive(Debug, PartialEq, Eq)]
pub struct VerifiedResponse {
    pub status: u16,
    pub time_ms: u64,
    pub head_seq: u64,
}

/// Why an answer does not verify.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("the signature is not 0x and 65 bytes of hex ending in v 27 or 28")]
    MalformedSignature,
    #[error("the signature is not the attested key's over these bytes")]
    WrongSigner,
    #[error("frame version {got} is not {want}")]
    UnsupportedVersion { got: u8, want: u8 },
    #[error("a version {FRAME_VERSION_V2} frame names no head, or a version {FRAME_VERSION} frame names one")]
    FrameHead,
    #[error("frame {got} arrived where frame {expected} was due")]
    OutOfSequence { expected: u64, got: u64 },
    #[error("an earlier frame on this connection failed")]
    ConnectionFailed,
    #[error("no ML-DSA signature, which the attested identity requires")]
    MissingPqSignature,
    #[error("the ML-DSA signature is not 3309 bytes of standard base64")]
    MalformedPqSignature,
    #[error("the ML-DSA signature is not the attested key's over these bytes")]
    WrongPqSigner,
    #[error("the ML-DSA public key is not 1952 bytes of standard base64")]
    MalformedPqKey,
    #[error("no ML-DSA signature confirmed frame {oldest} within {budget_ms} ms")]
    PqDeadline { oldest: u64, budget_ms: u64 },
    #[error("no ML-DSA signature confirmed frame {oldest} within {PQ_FRAME_BUDGET} frames")]
    PqFrameBudget { oldest: u64 },
    #[error("a chain point named frame {got}, which is not the last frame verified")]
    MisplacedPoint { got: u64 },
}

/// Why a received response does not verify.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReceivedError {
    /// The response lacks this header, so it is unsigned and is never relied on.
    #[error("no {0}: the response is unsigned")]
    Unsigned(&'static str),
    #[error("the response echoes another challenge than the one sent")]
    OtherChallenge,
    #[error("{0} is not a decimal number")]
    Malformed(&'static str),
    /// A v2 header that is not what it must be: the header, and what it must be.
    #[error("{0} is not {1}")]
    Invalid(&'static str, &'static str),
    #[error(transparent)]
    Signature(#[from] Error),
}

/// Parses a challenge: exactly 64 hex characters, without `0x`.
pub fn parse_challenge(text: &str) -> Option<[u8; 32]> {
    let mut challenge = [0; 32];
    hex::decode_to_slice(text, &mut challenge).ok()?;
    Some(challenge)
}

/// The digest a response signature covers.
pub fn response_digest(deployment: &Deployment, response: &Response<'_>) -> [u8; 32] {
    let mut h = Keccak256::new();
    h.update(RESPONSE_TAG);
    h.update(deployment.chain_id.to_be_bytes());
    h.update(deployment.vault);
    h.update(response.challenge);
    h.update(response.time_ms.to_be_bytes());
    h.update(response.head_seq.to_be_bytes());
    h.update(response.status.to_be_bytes());
    h.update(request_hash(response.method, response.path_and_query));
    h.update(Sha256::digest(response.request_body));
    h.update(Sha256::digest(response.body));
    h.finalize().into()
}

/// SHA-256 of `method`, a zero byte, and `path_and_query`; the zero byte keeps the two from
/// trading characters.
pub(crate) fn request_hash(method: &str, path_and_query: &str) -> [u8; 32] {
    Sha256::digest([method.as_bytes(), &[0], path_and_query.as_bytes()].concat()).into()
}

/// Checks that `signature`, from `X-Engine-Signature`, and `pq_signature`, from
/// `X-Engine-Signature-PQ`, are `signer`'s over `response` for `deployment` (`verify_hybrid`).
/// Error cases:
/// - the ECDSA signature is malformed, or not the signer's over this deployment and response
/// - the signer carries an ML-DSA key and the ML-DSA signature is absent, malformed, or not that
///   key's over this deployment and response
pub fn verify_response(
    signer: &Signer,
    deployment: &Deployment,
    response: &Response<'_>,
    signature: &str,
    pq_signature: Option<&str>,
) -> Result<(), Error> {
    verify_hybrid(signer, &response_digest(deployment, response), signature, pq_signature)
}

/// Checks a received response as `signer`'s answer to `request`, sent with `challenge`, for
/// `deployment`. The signature is checked against the challenge the client sent, never the one the
/// response echoes; an echoed challenge must still be the one sent.
/// Error cases:
/// - it echoes another challenge than `challenge`
/// - it carries no `X-Engine-Time`, `X-Engine-Seq`, or `X-Engine-Signature`, or a time or seq that
///   is not a decimal number
/// - its signatures fail as `verify_response` says
pub fn verify_received(
    signer: &Signer,
    deployment: &Deployment,
    challenge: &[u8; 32],
    request: &SentRequest<'_>,
    received: &Received<'_>,
) -> Result<VerifiedResponse, ReceivedError> {
    if let Some(echoed) = received.challenge
        && parse_challenge(echoed) != Some(*challenge)
    {
        return Err(ReceivedError::OtherChallenge);
    }
    let number = |value: Option<&str>, header: &'static str| -> Result<u64, ReceivedError> {
        value.ok_or(ReceivedError::Unsigned(header))?.parse().map_err(|_| ReceivedError::Malformed(header))
    };
    let time_ms = number(received.time, TIME_HEADER)?;
    let head_seq = number(received.seq, SEQ_HEADER)?;
    let signature = received.signature.ok_or(ReceivedError::Unsigned(SIGNATURE_HEADER))?;
    let response = Response {
        challenge: *challenge,
        time_ms,
        head_seq,
        status: received.status,
        method: request.method,
        path_and_query: request.path_and_query,
        request_body: request.body,
        body: received.body,
    };
    verify_response(signer, deployment, &response, signature, received.pq_signature)?;
    Ok(VerifiedResponse { status: received.status, time_ms, head_seq })
}

#[cfg(test)]
mod test_keys;
#[cfg(test)]
mod tests;
