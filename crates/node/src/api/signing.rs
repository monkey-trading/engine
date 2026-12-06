//! Signed answers: the enclave's keys sign every `/v1` response a client relies on, over the request
//! it answers with its body, the client's challenge, the node's time, the log head, and the status
//! and body as sent (`engine_wire::response_digest`), with both halves of the hybrid signature:
//! ECDSA in `X-Engine-Signature` and ML-DSA-65 in `X-Engine-Signature-PQ`. A stream frame carries
//! ECDSA, and at a chain point the ML-DSA half too, over the frame chain (`engine_wire::frames`).
//! Health, the attestation and its collateral,
//! and the archive stay unsigned: the attestation and the archive's catalog authenticate
//! themselves, and health carries nothing to rely on. This layer sits inside the browser origin
//! check, the per-client rate limit, and the body read, so a refused request (a 403 stream upgrade
//! from an unlisted origin, 429, 408, 413) costs no signature, and its unsigned refusal is the
//! client's to discard. A listed origin's preflight is answered there too, unsigned: it has no body,
//! and the browser, not the page, reads it.
//!
//! The time is the host clock, signed only while it is within the drift bound of the latest trusted
//! time sample, as the sequencer's stamps must be; without that, the answer goes out unsigned, which
//! a client takes as no answer. The signature binds the bytes of a request and its challenge, not
//! one delivery of them: each copy a man in the middle sends gets its own genuine answer, so a
//! client confirms a refusal of a state-changing request with a fresh signed read of the account.

use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{Request, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderValue, Method};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use engine_core::types::AccountId;
use engine_wire::{
    CHALLENGE_HEADER, Connection, Deployment, PQ_SIGNATURE_HEADER, SEQ_HEADER, SIGNATURE_HEADER, TIME_HEADER,
    frame_digest_of_hash, parse_challenge, response_digest,
};
use tracing::{debug, error};

use crate::api::{ApiError, ApiState};
use crate::tee::{EnclaveKey, HybridSignature};
use crate::trusted_time::TrustedClock;

/// Routes whose responses go unsigned; `/v1/archive/` and everything under it is unsigned too.
const UNSIGNED_ROUTES: [&str; 3] = ["/v1/health", "/v1/attestation", "/v1/attestation/collateral"];
const ARCHIVE: &str = "/v1/archive/";

/// What the API signs answers with: the enclave key, the deployment every signature names, the
/// clock whose time it signs, and how often a signed stream connection gets a heartbeat.
pub(crate) struct Signing {
    key: Arc<EnclaveKey>,
    deployment: Deployment,
    time: TrustedClock,
    pub(crate) heartbeat_interval: Duration,
    /// The liveness rule's gate: while it fences, nothing is signed (`liveness`).
    gate: crate::liveness::Gate,
    /// The v2 heads the enclave signs, which every signed stream connection carries.
    pub(crate) heads: Option<tokio::sync::watch::Receiver<Option<crate::log_heads::SignedHead>>>,
    /// The vault's signer epoch and the key it names, as the liveness rule last read them.
    vault_signer: Option<tokio::sync::watch::Receiver<Option<crate::liveness::VaultSigner>>>,
    /// The enclave key's vouches for candidates' standby keys, with the rule's chain access.
    vouching: Option<Arc<Vouching>>,
}

/// A frame's signatures: its digest, which the next frame chains to, the ECDSA signature over it, and
/// at a chain point the ML-DSA signature, in base64.
pub(crate) struct FrameSignature {
    pub digest: [u8; 32],
    pub sig: String,
    pub pq: Option<String>,
}

/// The operator's vouching for standby keys over the custody quorum.
pub(crate) type Vouching = crate::standby_key::vouch::Service<crate::custody::StandbyReader>;

impl Signing {
    /// Signs with `key` for the vault `vault` on `chain_id`, at the times `time` reads.
    pub(crate) fn new(
        key: Arc<EnclaveKey>,
        chain_id: u64,
        vault: AccountId,
        heartbeat_interval: Duration,
        time: TrustedClock,
    ) -> Self {
        let deployment = Deployment { chain_id, vault: vault.0 };
        let (gate, heads, vault_signer, vouching) = (Default::default(), None, None, None);
        Self { key, deployment, time, heartbeat_interval, gate, heads, vault_signer, vouching }
    }

    /// This signing, stopped while `gate` fences, with the signed heads `heads` carries on every
    /// signed stream connection, and the vault's signer as the liveness rule reads it.
    pub(crate) fn with_liveness(
        self,
        gate: crate::liveness::Gate,
        heads: tokio::sync::watch::Receiver<Option<crate::log_heads::SignedHead>>,
        vault_signer: tokio::sync::watch::Receiver<Option<crate::liveness::VaultSigner>>,
    ) -> Self {
        Self { gate, heads: Some(heads), vault_signer: Some(vault_signer), ..self }
    }

    /// This signing, vouching for standby keys with `vouching`.
    pub(crate) fn with_vouching(self, vouching: Option<Arc<Vouching>>) -> Self {
        Self { vouching, ..self }
    }

    /// The enclave key's vouching for standby keys, if this node vouches.
    pub(crate) fn vouching(&self) -> Option<&Vouching> {
        self.vouching.as_deref()
    }

    /// The enclave address every answer is signed by.
    pub(crate) fn enclave(&self) -> AccountId {
        AccountId(self.key.address())
    }

    /// The vault's signer epoch and the key it names, as the liveness rule last read them.
    pub(crate) fn vault_signer(&self) -> Option<crate::liveness::VaultSigner> {
        self.vault_signer.as_ref().and_then(|signer| *signer.borrow())
    }

    /// What trusted time shows now.
    pub(crate) fn time_state(&self) -> crate::trusted_time::TimeState {
        self.time.state()
    }

    /// The time to sign an answer with now, or `None` while trusted time does not bound the host
    /// clock, or the liveness rule's fence stops the enclave, when nothing may be signed.
    pub(crate) fn time_ms(&self) -> Option<u64> {
        if !self.gate.signs() {
            return None;
        }
        self.time.now_ms().and_then(|ms| u64::try_from(ms).ok())
    }

    /// The enclave's hybrid signature over `response`.
    /// Error cases:
    /// - the ML-DSA half cannot be signed (see `EnclaveKey::sign_hybrid`)
    pub(crate) fn sign_response(&self, response: &engine_wire::Response<'_>) -> anyhow::Result<HybridSignature> {
        self.key.sign_hybrid(response_digest(&self.deployment, response))
    }

    /// The digest of frame `n` of `connection`, chained to `previous`, and the enclave key's
    /// signatures over it: ECDSA, and at a chain point (`point`) ML-DSA too.
    /// Error cases:
    /// - see `sign_frame_of_hash`
    #[cfg(test)]
    pub(crate) fn sign_frame(
        &self,
        connection: &Connection,
        previous: &[u8; 32],
        (n, time_ms): (u64, u64),
        msg: &str,
        point: bool,
    ) -> anyhow::Result<FrameSignature> {
        use sha2::{Digest, Sha256};
        self.sign_frame_of_hash(connection, previous, (n, time_ms), &Sha256::digest(msg.as_bytes()).into(), point)
    }

    /// The enclave's ML-DSA signature over `digest`, a frame already sent, as a bare chain point: signed
    /// whatever trusted time shows, since the frame's own time was bounded when it was signed, but
    /// `None` while the liveness rule's fence stops the enclave.
    /// Error cases:
    /// - the ML-DSA half cannot be signed (see `EnclaveKey::sign_pq`)
    pub(crate) fn sign_point(&self, digest: [u8; 32]) -> Option<anyhow::Result<String>> {
        self.gate.signs().then(|| self.key.sign_pq(digest))
    }

    /// `sign_frame` for a message whose SHA-256 is already known.
    /// Error cases:
    /// - at a chain point, the ML-DSA half cannot be signed (see `EnclaveKey::sign_hybrid`)
    pub(crate) fn sign_frame_of_hash(
        &self,
        connection: &Connection,
        previous: &[u8; 32],
        (n, time_ms): (u64, u64),
        msg_sha256: &[u8; 32],
        point: bool,
    ) -> anyhow::Result<FrameSignature> {
        let digest = frame_digest_of_hash(&self.deployment, connection, previous, n, time_ms, msg_sha256);
        let (sig, pq) = match point {
            true => {
                let HybridSignature { ecdsa, pq } = self.key.sign_hybrid(digest)?;
                (ecdsa, Some(pq))
            }
            false => (self.sign_between_points(digest), None),
        };
        Ok(FrameSignature { digest, sig, pq })
    }

    /// The enclave's ECDSA signature over `digest`, a frame between chain points.
    #[expect(clippy::disallowed_methods, reason = "a frame between chain points, which the next point's ML-DSA covers")]
    fn sign_between_points(&self, digest: [u8; 32]) -> String {
        self.key.sign_chained(digest)
    }
}

/// Signs the response to a `/v1` request outside `UNSIGNED_ROUTES` and the archive, and adds the
/// two signatures, the time, the log head's seq, and the challenge they cover as `X-Engine-*` headers,
/// and marks every answer `Cache-Control: no-store`. A
/// request without `X-Engine-Challenge` is answered under 32 zero bytes; one with a challenge that
/// is not 64 hex characters gets an unsigned 400, since there is no challenge to sign it under. While
/// trusted time does not bound the host clock, the response goes out as it is, unsigned.
pub(super) async fn sign_responses(State(s): State<ApiState>, req: Request, next: Next) -> Response {
    let path = req.uri().path();
    if !path.starts_with("/v1/") || UNSIGNED_ROUTES.contains(&path) || path.starts_with(ARCHIVE) {
        return next.run(req).await;
    }
    let challenge = match req.headers().get(CHALLENGE_HEADER) {
        None => [0; 32],
        Some(value) => match value.to_str().ok().and_then(parse_challenge) {
            Some(challenge) => challenge,
            None => {
                let refusal = format!("{CHALLENGE_HEADER} must be 64 hex characters");
                return ApiError::BadRequest(refusal).into_response();
            }
        },
    };
    let method = req.method().clone();
    let target = req.uri().path_and_query().map_or(path, |target| target.as_str()).to_owned();
    // `read_body` has already read the request body, so this only takes it out of the request.
    let (parts, request_body) = req.into_parts();
    let request_body = match collect(request_body, "request").await {
        Ok(body) => body,
        Err(e) => return e.into_response(),
    };
    let response = next.run(Request::from_parts(parts, Body::from(request_body.clone()))).await;
    let (mut parts, body) = response.into_parts();
    // Every signed route answers from memory; only the archive streams its body.
    let body = match collect(body, "response").await {
        Ok(body) => body,
        Err(e) => return e.into_response(),
    };
    // A stored answer stays bound to the challenge of the request that fetched it, so nothing may
    // store one. The header is outside the signature's coverage.
    parts.headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    let Some(time_ms) = s.signing.time_ms() else {
        debug!(status = parts.status.as_u16(), "answer unsigned: trusted time does not bound the host clock");
        return Response::from_parts(parts, Body::from(body));
    };
    let head_seq = s.manifest.borrow().flushed.map_or(0, |head| head.seq);
    let response = engine_wire::Response {
        challenge,
        time_ms,
        head_seq,
        status: parts.status.as_u16(),
        method: method.as_str(),
        path_and_query: &target,
        request_body: &request_body,
        // The router drops a HEAD response's body after this layer, so none is sent.
        body: if method == Method::HEAD { &[] } else { &body },
    };
    let signature = match s.signing.sign_response(&response) {
        Ok(signature) => signature,
        Err(e) => {
            error!(alert = "response_signing_failed", "signing an answer: {e:#}");
            return ApiError::Internal.into_response();
        }
    };
    let headers = &mut parts.headers;
    headers.insert(SIGNATURE_HEADER, HeaderValue::from_str(&signature.ecdsa).expect("0x hex is a header value"));
    headers.insert(PQ_SIGNATURE_HEADER, HeaderValue::from_str(&signature.pq).expect("base64 is a header value"));
    headers.insert(TIME_HEADER, HeaderValue::from(time_ms));
    headers.insert(SEQ_HEADER, HeaderValue::from(head_seq));
    headers.insert(CHALLENGE_HEADER, HeaderValue::from_str(&hex::encode(challenge)).expect("hex is a header value"));
    Response::from_parts(parts, Body::from(body))
}

/// The whole of `body`, a `what` body held in memory.
/// Error cases:
/// - the body fails while it is read: a Critical alert, and `Internal` to answer in its place
async fn collect(body: Body, what: &str) -> Result<Bytes, ApiError> {
    to_bytes(body, usize::MAX).await.map_err(|e| {
        error!(alert = "response_signing_failed", "reading a {what} body to sign: {e}");
        ApiError::Internal
    })
}
