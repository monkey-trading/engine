//! This module checks a watcher's signed status (`engine_wire::watcher`) for a status page. The page lists each watcher
//! by its URL, its address and the id of its ML-DSA-65 key. It reads `GET /v1/status` from each watcher itself, checks
//! the answer with `verifyWatcherStatus`, and gets the watcher's state from `watcherHealth`. No answer passes through
//! the trading server.

use engine_wire::watcher::{Health, ListedWatcher, WatcherStatus, health, verify_status};
use wasm_bindgen::prelude::*;

/// Checks a watcher's answer to `GET /v1/status` as the status of the watcher listed under `address` and `pqKeyId`, for
/// the deployment of chain `chainId` and vault `vault`. Returns the status's JSON exactly as the watcher signed it. The
/// function accepts the body as received, and the values of `X-Watcher-Signature` and `X-Watcher-Signature-PQ`, which
/// are `null` or `undefined` when absent.
/// Error cases:
/// - a signature header is absent
/// - `address` or `vault` is not `0x` and 40 hex digits, or `pqKeyId` is not `0x` and 64 hex digits
/// - see `engine_wire::watcher::verify_status`
#[wasm_bindgen(js_name = verifyWatcherStatus)]
#[allow(clippy::too_many_arguments)]
pub fn verify_watcher_status(
    body: &[u8],
    signature: Option<String>,
    pq_signature: Option<String>,
    address: &str,
    pq_key_id: &str,
    chain_id: u64,
    vault: &str,
) -> Result<String, String> {
    let listed = ListedWatcher {
        address: crate::address(address, "watcher's address")?,
        pq_key_id: key_id(pq_key_id)?,
        chain_id,
        vault: crate::address(vault, "vault")?,
    };
    let signature = signature.ok_or("the answer has no X-Watcher-Signature header")?;
    let pq_signature = pq_signature.ok_or("the answer has no X-Watcher-Signature-PQ header")?;
    verify_status(body, &signature, &pq_signature, &listed).map_err(|err| err.to_string())?;
    String::from_utf8(body.to_vec()).map_err(|_| "the status is not UTF-8".into())
}

/// Returns the state of a watcher whose status `verifyWatcherStatus` returned, as JSON. `nowMs` is the page's Unix time
/// in milliseconds, and `headStampMs` is the timestamp of the newest instruction that the page has seen in the log. The
/// JSON's `state` is `healthy`, `behind` or `silent`, and it gives `reasons` or `reason` for any state but `healthy`. A
/// page shows a watcher whose status fails `verifyWatcherStatus` as `unverified`.
/// Error cases:
/// - the status is not a watcher status's JSON, or a time is not a finite number of zero or more
#[wasm_bindgen(js_name = watcherHealth)]
pub fn watcher_health(status: &str, now_ms: f64, head_stamp_ms: f64) -> Result<String, String> {
    let status: WatcherStatus =
        serde_json::from_str(status).map_err(|err| format!("the status does not parse: {err}"))?;
    let (now, head) = (time(now_ms, "nowMs")?, time(head_stamp_ms, "headStampMs")?);
    let state: Health = health(&status, now, head);
    Ok(serde_json::to_string(&state).expect("a state's JSON"))
}

/// Returns the 32 bytes that `text` gives as `0x` and 64 hex digits.
/// Error cases:
/// - no `0x` prefix, or not 64 hex digits after it
fn key_id(text: &str) -> Result<[u8; 32], String> {
    let mut bytes = [0; 32];
    text.strip_prefix("0x")
        .and_then(|hex| hex::decode_to_slice(hex, &mut bytes).ok())
        .ok_or_else(|| "the watcher's pqKeyId is not 0x and 64 hex digits".to_owned())?;
    Ok(bytes)
}

/// Returns `ms`, a Unix time in milliseconds, as a whole number.
/// Error cases:
/// - it is not a finite number of zero or more
fn time(ms: f64, what: &str) -> Result<u64, String> {
    (ms.is_finite() && ms >= 0.0).then_some(ms as u64).ok_or_else(|| format!("{what} is not a time"))
}

#[cfg(test)]
mod tests;
