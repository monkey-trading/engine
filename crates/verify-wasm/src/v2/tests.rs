//! The v2 vectors through the browser entry points: each answer and connection ends as recorded, with the
//! history it names, and a v2 page takes no v1 answer.

use serde::Deserialize;

use super::*;

const VECTORS: &str = include_str!("../../../wire/tests/vectors.json");

#[test]
fn every_v2_response_vector_ends_as_recorded() {
    let vectors: Vectors = serde_json::from_str(VECTORS).unwrap();
    assert!(!vectors.responses_v2.is_empty());
    for v in &vectors.responses_v2 {
        let result = verify(&vectors, v, &v.head, v.pq_signature.clone());
        match (&v.error, result) {
            (None, Ok(r)) => {
                assert_eq!((r.status, r.time_ms, r.head_seq), (v.status, v.time_ms as f64, v.head_seq), "{}", v.name);
                let h = r.history;
                assert_eq!(
                    (h.epoch, h.turn, h.position, h.seq),
                    (v.head.epoch, v.head.turn, v.head.position, v.head.seq)
                );
                assert_eq!(h.prefix(), v.head.prefix, "{}", v.name);
                // The inner hash a fault proof takes gives the digest the answer's signature is over.
                let expected = expected(&vectors, v.chain_id, &v.vault, &v.challenge);
                let head = engine_wire::Head {
                    epoch: h.epoch,
                    turn: h.turn,
                    position: h.position,
                    seq: h.seq,
                    prefix: h.prefix,
                };
                let digest =
                    engine_wire::digest_of_inner(engine_wire::RESPONSE_TAG_V2, &expected.deployment, &head, &r.inner);
                engine_wire::verify_ecdsa(&expected.signer.address(), &digest, &v.signature).expect(&v.name);
                assert_eq!(r.inner(), engine_wire::prefix_hex(&r.inner));
            }
            (Some(kind), Err(message)) => assert_eq!(message, message_of(kind), "{}", v.name),
            (expected, result) => panic!("{}: expected {expected:?}, got {:?}", v.name, result.err()),
        }
    }
}

#[test]
fn a_v2_page_takes_no_answer_without_its_history() {
    let vectors: Vectors = serde_json::from_str(VECTORS).unwrap();
    let v = vectors.responses_v2.iter().find(|v| v.error.is_none()).unwrap();
    let expected = expected(&vectors, v.chain_id, &v.vault, &v.challenge);
    let refused = verify_response_v2(
        &expected,
        &v.method,
        &v.path_and_query,
        v.request_body.as_bytes(),
        v.status,
        Some(v.signature.clone()),
        v.pq_signature.clone(),
        Some(v.time_ms.to_string()),
        Some(v.head_seq.to_string()),
        Some(v.challenge.clone()),
        None,
        None,
        None,
        None,
        None,
        v.body.as_bytes(),
    );
    assert_eq!(refused.err().as_deref(), Some("no x-engine-epoch: the response is unsigned"));
    let other = VectorHead { prefix: "0x12".into(), ..v.head.clone() };
    let refused = verify(&vectors, v, &other, v.pq_signature.clone()).err();
    assert_eq!(refused.as_deref(), Some("x-engine-prefix is not 0x and 64 hex characters"));
}

#[test]
fn every_v2_connection_vector_ends_as_recorded() {
    let vectors: Vectors = serde_json::from_str(VECTORS).unwrap();
    assert!(!vectors.connections_v2.is_empty());
    for v in &vectors.connections_v2 {
        let expected = expected(&vectors, v.chain_id, &v.vault, &v.challenge);
        let heartbeat = u32::try_from(v.heartbeat_interval_ms).unwrap();
        let mut verifier = FrameVerifier::new_v2(&expected, &v.path_and_query, Some(heartbeat));
        let results: Vec<Result<String, String>> = v
            .frames
            .iter()
            .zip(&v.arrivals)
            .map(|(frame, at)| verifier.verify_frame(&frame.to_string(), *at as f64))
            .collect();
        assert_eq!(results.iter().take_while(|r| r.is_ok()).count(), v.verified, "{}", v.name);
        let error = results.iter().find_map(|r| r.clone().err());
        let frame = v.frames.get(v.verified);
        assert_eq!(error, v.error.as_deref().map(|kind| frame_message_of(kind, frame)), "{}", v.name);
        assert_eq!(verifier.confirmed(), v.confirmed, "{}: confirmed", v.name);
        let history = verifier.history().map(|h| (h.epoch, h.turn, h.position, h.seq, h.prefix()));
        let recorded = v.history.as_ref().map(|h| (h.epoch, h.turn, h.position, h.seq, h.prefix.clone()));
        assert_eq!(history, recorded, "{}: history", v.name);
        assert_eq!(
            verifier.frame_inner().is_some(),
            recorded.is_some(),
            "{}: the inner hash beside the history",
            v.name
        );
    }
}

// ── Helpers ──

#[derive(Deserialize)]
struct Vectors {
    signer: String,
    pq_public_key: String,
    responses_v2: Vec<ResponseVector>,
    connections_v2: Vec<ConnectionVector>,
}

#[derive(Clone, Deserialize)]
struct VectorHead {
    epoch: u64,
    turn: u64,
    position: u16,
    seq: u64,
    prefix: String,
}

#[derive(Deserialize)]
struct ResponseVector {
    name: String,
    chain_id: u64,
    vault: String,
    challenge: String,
    time_ms: u64,
    head_seq: u64,
    status: u16,
    method: String,
    path_and_query: String,
    request_body: String,
    body: String,
    head: VectorHead,
    signature: String,
    pq_signature: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct ConnectionVector {
    name: String,
    chain_id: u64,
    vault: String,
    challenge: String,
    path_and_query: String,
    heartbeat_interval_ms: u64,
    frames: Vec<serde_json::Value>,
    arrivals: Vec<u64>,
    verified: usize,
    error: Option<String>,
    confirmed: Option<u64>,
    history: Option<VectorHead>,
}

fn expected(vectors: &Vectors, chain_id: u64, vault: &str, challenge: &str) -> ExpectedSigner {
    ExpectedSigner::new(&vectors.signer, &vectors.pq_public_key, chain_id, vault, challenge).unwrap()
}

/// Response vector `v` received naming `head`, with `pq` as its ML-DSA half.
fn verify(
    vectors: &Vectors,
    v: &ResponseVector,
    head: &VectorHead,
    pq: Option<String>,
) -> Result<VerifiedResponseV2, String> {
    verify_response_v2(
        &expected(vectors, v.chain_id, &v.vault, &v.challenge),
        &v.method,
        &v.path_and_query,
        v.request_body.as_bytes(),
        v.status,
        Some(v.signature.clone()),
        pq,
        Some(v.time_ms.to_string()),
        Some(v.head_seq.to_string()),
        Some(v.challenge.clone()),
        Some(head.epoch.to_string()),
        Some(head.turn.to_string()),
        Some(head.position.to_string()),
        Some(head.seq.to_string()),
        Some(head.prefix.clone()),
        v.body.as_bytes(),
    )
}

/// The message `engine_wire` gives for a v2 vector's error kind.
fn message_of(kind: &str) -> String {
    match kind {
        "wrong_signer" => "the signature is not the attested key's over these bytes",
        "missing_pq_signature" => "no ML-DSA signature, which the attested identity requires",
        "wrong_pq_signer" => "the ML-DSA signature is not the attested key's over these bytes",
        "frame_head" => "a version 3 frame names no head, or a version 2 frame names one",
        other => panic!("no message for {other}"),
    }
    .to_owned()
}

/// `message_of` for a connection's error at `frame`: an unsupported version names the frame's.
fn frame_message_of(kind: &str, frame: Option<&serde_json::Value>) -> String {
    match kind {
        "unsupported_version" => format!("frame version {} is not 3", frame.unwrap()["v"]),
        _ => message_of(kind),
    }
}
