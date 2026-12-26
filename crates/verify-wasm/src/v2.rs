//! Version 2 answers and frames, which name the history they come from: the signer epoch, the turn assignment, and
//! a log head's seq and cumulative command prefix (`engine_wire::Head`). A page that asks for them, with
//! `X-Engine-Version: 2` or the stream's `version=2`, verifies them here and takes nothing else, and may keep a
//! verified answer or frame as evidence: one naming a history the published log does not hold proves the
//! enclave's key signed two histories. A fault proof takes its history, its `inner` hash and its signature's halves.

use engine_wire::{Connection, Received, SentRequest};
use wasm_bindgen::prelude::*;

use crate::{ExpectedSigner, FrameVerifier};

/// The history a v2 answer or frame names.
#[wasm_bindgen]
#[derive(Clone, Copy)]
pub struct History {
    /// The vault's signer epoch the enclave signed under.
    #[wasm_bindgen(readonly)]
    pub epoch: u64,
    /// The turn assignment the enclave held: the turn, zero while none runs, and its position.
    #[wasm_bindgen(readonly)]
    pub turn: u64,
    #[wasm_bindgen(readonly)]
    pub position: u16,
    /// The seq of the log head it names.
    #[wasm_bindgen(readonly)]
    pub seq: u64,
    prefix: [u8; 32],
}

/// What a verified v2 response's signature vouches for besides its body.
#[wasm_bindgen]
pub struct VerifiedResponseV2 {
    #[wasm_bindgen(readonly)]
    pub status: u16,
    /// The node's time when it answered, in Unix milliseconds.
    #[wasm_bindgen(readonly, js_name = timeMs)]
    pub time_ms: f64,
    /// The seq of the last command the log had stored when it answered.
    #[wasm_bindgen(readonly, js_name = headSeq)]
    pub head_seq: u64,
    /// The history it names.
    #[wasm_bindgen(readonly)]
    pub history: History,
    inner: [u8; 32],
}

#[wasm_bindgen]
impl History {
    /// The cumulative command prefix at `seq`: `0x` and 64 lower-case hex digits.
    #[wasm_bindgen(getter)]
    pub fn prefix(&self) -> String {
        engine_wire::prefix_hex(&self.prefix)
    }
}

#[wasm_bindgen]
impl VerifiedResponseV2 {
    /// The hash of everything but its history that it binds (`engine_wire::response_inner`), which a fault proof takes
    /// beside the history: `0x` and 64 lower-case hex digits.
    #[wasm_bindgen(getter)]
    pub fn inner(&self) -> String {
        engine_wire::prefix_hex(&self.inner)
    }
}

impl From<engine_wire::Head> for History {
    fn from(head: engine_wire::Head) -> Self {
        Self { epoch: head.epoch, turn: head.turn, position: head.position, seq: head.seq, prefix: head.prefix }
    }
}

/// Verifies a response as `expected`'s v2 answer to the request sent with `X-Engine-Version: 2`: its method, path
/// and query, and body exactly as sent; the status; the values of `X-Engine-Signature`, `X-Engine-Signature-PQ`,
/// `X-Engine-Time`, `X-Engine-Seq`, `X-Engine-Challenge`, `X-Engine-Epoch`, `X-Engine-Turn`, `X-Engine-Position`,
/// `X-Engine-History-Seq` and `X-Engine-Prefix` (`null` or `undefined` when absent); and the body as received. A v1
/// answer, which names no history, is refused.
/// Error cases:
/// - see `engine_wire::verify_received_v2`
#[wasm_bindgen(js_name = verifyResponseV2)]
#[allow(clippy::too_many_arguments)]
pub fn verify_response_v2(
    expected: &ExpectedSigner,
    method: &str,
    path_and_query: &str,
    request_body: &[u8],
    status: u16,
    signature: Option<String>,
    pq_signature: Option<String>,
    time: Option<String>,
    seq: Option<String>,
    challenge: Option<String>,
    epoch: Option<String>,
    turn: Option<String>,
    position: Option<String>,
    history_seq: Option<String>,
    prefix: Option<String>,
    body: &[u8],
) -> Result<VerifiedResponseV2, String> {
    let request = SentRequest { method, path_and_query, body: request_body };
    let received = Received {
        status,
        signature: signature.as_deref(),
        pq_signature: pq_signature.as_deref(),
        time: time.as_deref(),
        seq: seq.as_deref(),
        challenge: challenge.as_deref(),
        epoch: epoch.as_deref(),
        turn: turn.as_deref(),
        position: position.as_deref(),
        history_seq: history_seq.as_deref(),
        prefix: prefix.as_deref(),
        body,
    };
    let (signer, deployment) = (&expected.signer, &expected.deployment);
    let verified = engine_wire::verify_received_v2(signer, deployment, &expected.challenge, &request, &received)
        .map_err(|err| err.to_string())?;
    Ok(VerifiedResponseV2 {
        status: verified.status,
        time_ms: verified.time_ms as f64,
        head_seq: verified.head_seq,
        history: verified.head.into(),
        inner: verified.inner,
    })
}

#[wasm_bindgen]
impl FrameVerifier {
    /// A verifier for a connection opened with `version=2`, as `new` makes one for v1: every frame must be a v2
    /// frame naming its history, and a v1 frame fails the connection.
    #[wasm_bindgen(js_name = newV2)]
    pub fn new_v2(expected: &ExpectedSigner, path_and_query: &str, heartbeat_interval_ms: Option<u32>) -> Self {
        let connection = Connection::new(expected.challenge, path_and_query);
        let heartbeat = heartbeat_interval_ms.map_or(engine_wire::MAX_HEARTBEAT_INTERVAL_MS, u64::from);
        let inner =
            engine_wire::FrameVerifier::new_v2(expected.signer.clone(), expected.deployment, connection, heartbeat);
        Self { inner }
    }

    /// The history the last frame verified names; `undefined` on a v1 connection or before a frame.
    #[wasm_bindgen(getter)]
    pub fn history(&self) -> Option<History> {
        self.inner.head().map(History::from)
    }

    /// The hash of everything but its history that the last frame verified binds (`engine_wire::frame_inner`), which
    /// a fault proof takes beside the history: `0x` and 64 lower-case hex digits; `undefined` on a v1 connection or
    /// before a frame.
    #[wasm_bindgen(getter = inner)]
    pub fn frame_inner(&self) -> Option<String> {
        self.inner.inner().map(|inner| engine_wire::prefix_hex(&inner))
    }
}

#[cfg(test)]
mod tests;
