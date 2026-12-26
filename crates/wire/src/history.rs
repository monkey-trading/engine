//! Version 2 of signed answers and frames, which name the history they come from. Beside what version 1 binds, a v2
//! digest binds the signer epoch the enclave signs under, the turn assignment it holds (turn and position, zeros while
//! no turn runs), and a log head: the head's seq and the cumulative command prefix there, which a checkpoint's prefix
//! and a log head's link also carry. A key that shows clients another history than the published log therefore signs a
//! v2 answer or frame that a checkpoint, a log head or another v2 answer or frame of its epoch contradicts at the same
//! seq, which `FaultProof` takes as evidence. A v2 answer whose body is false but which names the true history
//! contradicts nothing.
//!
//! A v2 digest is keccak-256 over, in order and at fixed widths: the tag (`engine.response.v2` or `engine.frame.v2`),
//! the chain id (u64 big-endian), the vault (20 bytes), the epoch (u64 BE), the turn (u64 BE), the position (u16 BE),
//! the head's seq (u64 BE), its prefix (32 bytes), and the inner hash. A response's inner hash is keccak-256 over the
//! challenge (32 bytes), the node's time (u64 BE), the seq of the last command the log had stored (u64 BE, as v1's
//! `X-Engine-Seq`), the status (u16 BE), the request hash, SHA-256 of the request body and SHA-256 of the response
//! body: what a v1 digest binds besides the deployment, in its order. A frame's inner hash is keccak-256 over the
//! connection's challenge, the request hash of the `GET` that opened it, the previous frame's digest (32 zero bytes for
//! the first), the frame's place `n` (u64 BE), the node's time (u64 BE) and SHA-256 of the message. The fields a proof
//! reads come first, so a contract recomputes the digest from them and the inner hash alone.
//!
//! A client asks for v2 answers with the request header `X-Engine-Version: 2`, and for v2 frames with the stream
//! parameter `version=2`. A v2 answer carries the head in `X-Engine-Epoch`, `X-Engine-Turn`, `X-Engine-Position`,
//! `X-Engine-History-Seq` and `X-Engine-Prefix`, beside `X-Engine-Seq` as in v1, and a v2 frame (envelope `v` 3) in its
//! `head`. A client that asked for v2 takes nothing else, so no server can answer it in version 1.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest as _, Sha256};
use sha3::{Digest, Keccak256};

use crate::{
    Connection, Deployment, Error, Received, ReceivedError, Response, SEQ_HEADER, SIGNATURE_HEADER, SentRequest,
    TIME_HEADER, parse_challenge, request_hash, verify_hybrid,
};

/// The v2 response digest's domain tag.
pub const RESPONSE_TAG_V2: &[u8] = b"engine.response.v2";
/// The v2 frame digest's domain tag.
pub const FRAME_TAG_V2: &[u8] = b"engine.frame.v2";
/// The request header with which a client asks for a v2 answer, and the response header naming an answer's version;
/// its value is `2`.
pub const VERSION_HEADER: &str = "x-engine-version";
/// The value of `X-Engine-Version` for a v2 answer, and of the stream parameter `version` for v2 frames.
pub const VERSION_2: &str = "2";
/// The response header that carries a v2 answer's signer epoch.
pub const EPOCH_HEADER: &str = "x-engine-epoch";
/// The response header that carries a v2 answer's turn.
pub const TURN_HEADER: &str = "x-engine-turn";
/// The response header that carries a v2 answer's position in its turn.
pub const POSITION_HEADER: &str = "x-engine-position";
/// The response header that carries the seq of a v2 answer's head.
pub const HISTORY_SEQ_HEADER: &str = "x-engine-history-seq";
/// The response header that carries a v2 answer's cumulative command prefix at its head, `0x` and 64 hex characters.
pub const PREFIX_HEADER: &str = "x-engine-prefix";

/// The history a v2 answer or frame names: the signer epoch, the turn assignment, and a log head's seq and the
/// cumulative command prefix there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Head {
    pub epoch: u64,
    pub turn: u64,
    pub position: u16,
    pub seq: u64,
    #[serde(serialize_with = "prefix_out", deserialize_with = "prefix_in")]
    pub prefix: [u8; 32],
}

impl Head {
    /// The v2 digest under `tag` for `deployment`, this head and `inner`.
    fn digest(&self, tag: &[u8], deployment: &Deployment, inner: &[u8; 32]) -> [u8; 32] {
        let mut h = Keccak256::new();
        h.update(tag);
        h.update(deployment.chain_id.to_be_bytes());
        h.update(deployment.vault);
        h.update(self.epoch.to_be_bytes());
        h.update(self.turn.to_be_bytes());
        h.update(self.position.to_be_bytes());
        h.update(self.seq.to_be_bytes());
        h.update(self.prefix);
        h.update(inner);
        h.finalize().into()
    }
}

/// The v2 digest under `tag`, `RESPONSE_TAG_V2` or `FRAME_TAG_V2`, of an answer or frame naming `head` whose inner hash
/// is `inner` (`response_inner`, `frame_inner`): what a proof recomputes from the fields it reads.
pub fn digest_of_inner(tag: &[u8], deployment: &Deployment, head: &Head, inner: &[u8; 32]) -> [u8; 32] {
    head.digest(tag, deployment, inner)
}

/// A prefix as `0x` and 64 lowercase hex characters.
pub fn prefix_hex(prefix: &[u8; 32]) -> String {
    format!("0x{}", hex::encode(prefix))
}

/// Parses a prefix: `0x` and exactly 64 hex characters.
pub fn parse_prefix(text: &str) -> Option<[u8; 32]> {
    let mut prefix = [0; 32];
    hex::decode_to_slice(text.strip_prefix("0x")?, &mut prefix).ok()?;
    Some(prefix)
}

fn prefix_out<S: Serializer>(prefix: &[u8; 32], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&prefix_hex(prefix))
}

fn prefix_in<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[u8; 32], D::Error> {
    let text = String::deserialize(deserializer)?;
    parse_prefix(&text).ok_or_else(|| serde::de::Error::custom("a prefix is 0x and 64 hex characters"))
}

/// A response's inner hash: what v1 binds of it besides the deployment.
pub fn response_inner(response: &Response<'_>) -> [u8; 32] {
    let mut h = Keccak256::new();
    h.update(response.challenge);
    h.update(response.time_ms.to_be_bytes());
    h.update(response.head_seq.to_be_bytes());
    h.update(response.status.to_be_bytes());
    h.update(request_hash(response.method, response.path_and_query));
    h.update(Sha256::digest(response.request_body));
    h.update(Sha256::digest(response.body));
    h.finalize().into()
}

/// The digest a v2 response signature covers: `response` under `head`.
pub fn response_digest_v2(deployment: &Deployment, head: &Head, response: &Response<'_>) -> [u8; 32] {
    head.digest(RESPONSE_TAG_V2, deployment, &response_inner(response))
}

/// A frame's inner hash: what v1 binds of it besides the deployment.
pub fn frame_inner(
    connection: &Connection,
    previous: &[u8; 32],
    n: u64,
    time_ms: u64,
    msg_sha256: &[u8; 32],
) -> [u8; 32] {
    let mut h = Keccak256::new();
    h.update(connection.challenge);
    h.update(connection.request);
    h.update(previous);
    h.update(n.to_be_bytes());
    h.update(time_ms.to_be_bytes());
    h.update(msg_sha256);
    h.finalize().into()
}

/// The digest a v2 frame's signatures cover: frame `n` on `connection`, after the frame whose digest is `previous`,
/// signed at `time_ms` over `msg`, under `head`.
pub fn frame_digest_v2(
    deployment: &Deployment,
    head: &Head,
    connection: &Connection,
    previous: &[u8; 32],
    n: u64,
    time_ms: u64,
    msg: &str,
) -> [u8; 32] {
    frame_digest_v2_of_hash(deployment, head, connection, previous, n, time_ms, &Sha256::digest(msg.as_bytes()).into())
}

/// `frame_digest_v2` for a message whose SHA-256 the caller already has.
pub fn frame_digest_v2_of_hash(
    deployment: &Deployment,
    head: &Head,
    connection: &Connection,
    previous: &[u8; 32],
    n: u64,
    time_ms: u64,
    msg_sha256: &[u8; 32],
) -> [u8; 32] {
    head.digest(FRAME_TAG_V2, deployment, &frame_inner(connection, previous, n, time_ms, msg_sha256))
}

/// Checks that `signature` and `pq_signature` are `signer`'s over the v2 `response` under `head` for `deployment`
/// (`verify_hybrid`).
/// Error cases:
/// - as `verify_response`, over the v2 digest
pub fn verify_response_v2(
    signer: &crate::Signer,
    deployment: &Deployment,
    head: &Head,
    response: &Response<'_>,
    signature: &str,
    pq_signature: Option<&str>,
) -> Result<(), Error> {
    verify_hybrid(signer, &response_digest_v2(deployment, head, response), signature, pq_signature)
}

/// What a verified v2 response's signature vouches for besides its body.
#[derive(Debug, PartialEq, Eq)]
pub struct VerifiedResponseV2 {
    pub status: u16,
    pub time_ms: u64,
    /// The seq of the last command the log had stored, as v1's `head_seq`.
    pub head_seq: u64,
    pub head: Head,
    /// The hash of everything else it binds (`response_inner`), which a fault proof takes beside `head`.
    pub inner: [u8; 32],
}

/// Checks a received response as `signer`'s v2 answer to `request`, sent with `challenge` and `X-Engine-Version: 2`,
/// for `deployment`, as `verify_received` checks a v1 answer. A response without the v2 headers is refused, so no
/// server answers a v2 request in version 1.
/// Error cases:
/// - it echoes another challenge than `challenge`
/// - it carries no `X-Engine-Time`, `X-Engine-Seq`, `X-Engine-Epoch`, `X-Engine-Turn`, `X-Engine-Position`,
///   `X-Engine-History-Seq`, `X-Engine-Prefix` or `X-Engine-Signature`, or a number that is not decimal, a position past
///   65535 or a prefix that is not `0x` and 64 hex characters
/// - its signatures fail as `verify_response_v2` says
pub fn verify_received_v2(
    signer: &crate::Signer,
    deployment: &Deployment,
    challenge: &[u8; 32],
    request: &SentRequest<'_>,
    received: &Received<'_>,
) -> Result<VerifiedResponseV2, ReceivedError> {
    if let Some(echoed) = received.challenge
        && parse_challenge(echoed) != Some(*challenge)
    {
        return Err(ReceivedError::OtherChallenge);
    }
    let number = |text: Option<&str>, header: &'static str| -> Result<u64, ReceivedError> {
        value(text, header)?.parse().map_err(|_| ReceivedError::Malformed(header))
    };
    let time_ms = number(received.time, TIME_HEADER)?;
    let head_seq = number(received.seq, SEQ_HEADER)?;
    let (epoch, turn) = (number(received.epoch, EPOCH_HEADER)?, number(received.turn, TURN_HEADER)?);
    let position = u16::try_from(number(received.position, POSITION_HEADER)?)
        .map_err(|_| ReceivedError::Invalid(POSITION_HEADER, "a position up to 65535"))?;
    let seq = number(received.history_seq, HISTORY_SEQ_HEADER)?;
    let prefix = parse_prefix(value(received.prefix, PREFIX_HEADER)?)
        .ok_or(ReceivedError::Invalid(PREFIX_HEADER, "0x and 64 hex characters"))?;
    let head = Head { epoch, turn, position, seq, prefix };
    let signature = value(received.signature, SIGNATURE_HEADER)?;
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
    verify_response_v2(signer, deployment, &head, &response, signature, received.pq_signature)?;
    Ok(VerifiedResponseV2 { status: received.status, time_ms, head_seq, head, inner: response_inner(&response) })
}

/// The value of `header` a response carried.
/// Error cases:
/// - it carried none
fn value<'a>(value: Option<&'a str>, header: &'static str) -> Result<&'a str, ReceivedError> {
    value.ok_or(ReceivedError::Unsigned(header))
}

#[cfg(test)]
mod tests;
