//! The watcher-status vectors through the browser entry points: each status verifies or fails as recorded, and each
//! that verifies is in the recorded state.

use serde::Deserialize;

use super::*;

const VECTORS: &str = include_str!("../../../wire/tests/vectors.json");

#[derive(Deserialize)]
struct Vectors {
    watcher_statuses: Vec<Vector>,
}

#[derive(Deserialize)]
struct Vector {
    name: String,
    address: String,
    pq_key_id: String,
    chain_id: u64,
    vault: String,
    body: String,
    signature: String,
    pq_signature: String,
    error: Option<String>,
    now_ms: Option<u64>,
    head_stamp_ms: Option<u64>,
    health: Option<serde_json::Value>,
}

#[test]
fn every_watcher_status_vector_ends_as_recorded() {
    let vectors: Vectors = serde_json::from_str(VECTORS).unwrap();
    assert!(!vectors.watcher_statuses.is_empty());
    for v in &vectors.watcher_statuses {
        let verified = verify_watcher_status(
            v.body.as_bytes(),
            Some(v.signature.clone()),
            Some(v.pq_signature.clone()),
            &v.address,
            &v.pq_key_id,
            v.chain_id,
            &v.vault,
        );
        match (&v.error, verified) {
            (None, Ok(status)) => {
                assert_eq!(status, v.body, "{}: the status as signed", v.name);
                let state = watcher_health(&status, v.now_ms.unwrap() as f64, v.head_stamp_ms.unwrap() as f64);
                let state: serde_json::Value = serde_json::from_str(&state.unwrap()).unwrap();
                assert_eq!(Some(state), v.health, "{}", v.name);
            }
            (Some(kind), Err(message)) => assert!(message.starts_with(message_of(kind)), "{}: {message}", v.name),
            (expected, result) => panic!("{}: expected {expected:?}, got {result:?}", v.name),
        }
    }
}

#[test]
fn a_status_without_both_signatures_or_with_a_malformed_listing_is_refused() {
    let vectors: Vectors = serde_json::from_str(VECTORS).unwrap();
    let v = vectors.watcher_statuses.iter().find(|v| v.error.is_none()).unwrap();
    let verify = |ecdsa: Option<&str>, pq: Option<&str>, address: &str, key_id: &str| {
        let (ecdsa, pq) = (ecdsa.map(Into::into), pq.map(Into::into));
        verify_watcher_status(v.body.as_bytes(), ecdsa, pq, address, key_id, v.chain_id, &v.vault).err()
    };
    let (ecdsa, pq) = (Some(v.signature.as_str()), Some(v.pq_signature.as_str()));
    assert_eq!(verify(None, pq, &v.address, &v.pq_key_id).unwrap(), "the answer has no X-Watcher-Signature header");
    assert_eq!(
        verify(ecdsa, None, &v.address, &v.pq_key_id).unwrap(),
        "the answer has no X-Watcher-Signature-PQ header"
    );
    assert!(verify(ecdsa, pq, "0x12", &v.pq_key_id).unwrap().contains("40 hex digits"));
    assert!(verify(ecdsa, pq, &v.address, "0x12").unwrap().contains("64 hex digits"));
    assert_eq!(watcher_health(&v.body, f64::NAN, 0.0).unwrap_err(), "nowMs is not a time");
}

/// The start of the message `engine_wire::watcher::StatusError` gives for a vector's error kind.
fn message_of(kind: &str) -> &'static str {
    match kind {
        "malformed" => "the body is not a watcher status",
        "version" => "the status is version",
        "other_address" => "the status names another address than the listed one",
        "other_key" => "the status's ML-DSA-65 key is not the listed one",
        "other_deployment" => "the status names chain",
        "signature" => "the signatures do not verify",
        other => panic!("no message for {other}"),
    }
}
