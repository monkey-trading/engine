//! V2 signed answers: a client that asks for them gets the history the sequencer released, verifiable only as v2;
//! the head they name is one the enclave could sign a log head at; and the answer and frames of
//! `contracts/test/fixtures/signed-answer-v2.json`, which `FaultProof`'s tests strike with, are the node's.

use super::*;
use std::net::SocketAddr;

use alloy::primitives::Address;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{HeaderMap, Request as HttpRequest};
use engine_wire::{
    CHALLENGE_HEADER, Connection, Deployment, EPOCH_HEADER, HISTORY_SEQ_HEADER, Head, POSITION_HEADER,
    PQ_SIGNATURE_HEADER, PREFIX_HEADER, ReceivedError, SEQ_HEADER, SIGNATURE_HEADER, SentRequest, TIME_HEADER,
    TURN_HEADER, VERSION_HEADER,
};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use tower::ServiceExt;

use crate::clock::test_clock::TestClock;
use crate::liveness::operator::Signing as Rule;
use crate::liveness::{Released, Signable};
use crate::tee::EnclaveKey;
use crate::test_support::{TestSequencer, dev_config, scratch_dir, trusted};

const CHALLENGE: &str = "8f0e5c2a9b7d41e6a3c0f19d2e84b7c65a1d0e3f9b2c7a48e6d1f05b3a9c2e71";
/// Wed 28 Oct 2026 00:00 UTC.
const NOW: Millis = 1_793_145_600_000;

#[tokio::test]
async fn a_v2_read_names_the_released_history_and_verifies_only_as_v2() {
    let dir = scratch_dir("signing-v2-read");
    let node = TestSequencer::start_legacy(&dir, 16);
    let mut history = node.history.clone();
    let named = tokio::time::timeout(Duration::from_secs(10), history.wait_for(Option::is_some)).await;
    let named = named.expect("a batch is released").unwrap().expect("a history");
    let mut state = super::signing_tests::state(&node, &dir, &dev_config().api);
    state.signing = Arc::new(signing().with_history(node.history.clone()));
    let app = router(state).layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 9))));

    let (status, headers, body) = call(&app, "/v1/markets", Some("2")).await;
    assert_eq!(status, StatusCode::OK);
    let value = |name: &str| headers.get(name).map(|value| value.to_str().unwrap());
    assert_eq!(value(VERSION_HEADER), Some("2"));
    let verified = verify_v2(&headers, &body).expect("a v2 answer verifies");
    assert_eq!(verified.head, named, "the answer names the released history");
    assert!(named.seq <= verified.head_seq, "the head named is durable");
    assert_eq!((named.turn, named.position), (0, 0), "no turn runs on this log");

    // The same answer is no v1 answer.
    assert_eq!(
        super::signing_tests::verify(("GET", "/v1/markets", b""), parse(), status, &headers, &body),
        Err(engine_wire::Error::WrongSigner)
    );
    // A client that asks for v1, or names no version, gets a v1 answer naming no history.
    for version in [Some("1"), None] {
        let (status, headers, body) = call(&app, "/v1/markets", version).await;
        assert!(headers.get(EPOCH_HEADER).is_none() && headers.get(VERSION_HEADER).is_none());
        assert_eq!(super::signing_tests::verify(("GET", "/v1/markets", b""), parse(), status, &headers, &body), Ok(()));
    }
    let (status, headers, _) = call(&app, "/v1/markets", Some("3")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(headers.get(SIGNATURE_HEADER).is_none(), "a refused version is answered unsigned");
}

/// A wrapped request carries its version, so a client that asks for v2 inside the wrap gets the v2 answer it would
/// get unwrapped.
#[tokio::test]
async fn a_wrapped_v2_read_is_answered_as_v2() {
    use engine_wire::wrap::{Exchange, InnerAnswer, InnerRequest, WRAPPED_PATH, seeded_rng, wrap};
    let dir = scratch_dir("signing-v2-wrapped");
    let node = TestSequencer::start_legacy(&dir, 16);
    let mut history = node.history.clone();
    let released = tokio::time::timeout(Duration::from_secs(10), history.wait_for(Option::is_some)).await;
    released.expect("a batch is released").unwrap();
    let mut state = super::signing_tests::state(&node, &dir, &dev_config().api);
    state.signing = Arc::new(signing().with_history(node.history.clone()));
    let app = router(state).layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 9))));

    let read = InnerRequest {
        method: "GET".into(),
        path: "/v1/markets".into(),
        challenge: Some(CHALLENGE.into()),
        version: Some("2".into()),
        body: Vec::new(),
    };
    let key = EnclaveKey::test_key();
    let encryption = key.decryption_key().encryption_key();
    let (sealed, mut client) = wrap(encryption, Exchange::Request, &read.encode(), &mut seeded_rng([7; 32])).unwrap();
    let post = HttpRequest::builder().method("POST").uri(WRAPPED_PATH).body(Body::from(sealed)).unwrap();
    let response = app.oneshot(post).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let sealed = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let answer = InnerAnswer::decode(&client.unwrap(&sealed).expect("the answer opens")).unwrap();
    let header = |(name, value): &(String, String)| (name.parse().unwrap(), value.parse().unwrap());
    let headers: HeaderMap = answer.headers.iter().map(header).collect();
    assert_eq!(headers.get(VERSION_HEADER).map(|value| value.to_str().unwrap()), Some("2"));
    verify_v2(&headers, &answer.body).expect("the wrapped v2 answer verifies as v2");
}

#[tokio::test]
async fn a_v2_answer_with_no_history_to_name_goes_out_unsigned() {
    let dir = scratch_dir("signing-v2-unnamed");
    let node = TestSequencer::start_legacy(&dir, 16);
    let mut state = super::signing_tests::state(&node, &dir, &dev_config().api);
    state.signing = Arc::new(signing().with_history(watch::channel(None).1));
    let app = router(state).layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 9))));
    let (status, headers, body) = call(&app, "/v1/markets", Some("2")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers.get(SIGNATURE_HEADER).is_none());
    assert_eq!(verify_v2(&headers, &body).err(), Some(ReceivedError::Unsigned(TIME_HEADER)));
    let (_, headers, _) = call(&app, "/v1/markets", None).await;
    assert!(headers.get(SIGNATURE_HEADER).is_some(), "a v1 answer names no history and is signed");
}

#[test]
fn the_history_named_is_where_the_rule_lets_the_enclave_sign_a_head() {
    let tip = Head { epoch: 4, turn: 20_765, position: 1, seq: 900, prefix: [0x90; 32] };
    let (_tip_tx, tip_rx) = watch::channel(Some(tip));
    assert_eq!(signing().with_history(tip_rx.clone()).history(), Some(tip), "with no rule, the released head");
    let (rule_tx, rule_rx) = watch::channel(Rule::Nothing);
    let gate = crate::liveness::Gate::default();
    gate.deadline(Some(u64::MAX), &trusted(Arc::new(TestClock::at(NOW))));
    let (heads, vault_signer) = (watch::channel(None).1, watch::channel(None).1);
    let signing = signing().with_liveness(gate.clone(), heads, vault_signer).with_history(tip_rx).with_rule(rule_rx);
    assert_eq!(signing.history(), None, "nothing before the rule's first read or confirmation");
    let now = u64::try_from(NOW).unwrap();
    rule_tx.send_replace(Rule::Tip(Some((4, 2)), u64::MAX));
    assert_eq!(signing.history(), Some(tip), "the tip where the rule signs there");
    rule_tx.send_replace(Rule::Tip(None, u64::MAX));
    assert_eq!(signing.history(), Some(tip), "the tip where no turn names the operator");
    rule_tx.send_replace(Rule::Tip(Some((3, 2)), u64::MAX));
    assert_eq!(signing.history(), None, "a tip under another epoch is none under this one");
    rule_tx.send_replace(Rule::Tip(Some((4, 2)), now - 1));
    assert_eq!(signing.history(), None, "a permission once another set may apply");
    let confirmed = |epoch, until| {
        let head = crate::log_heads::Head { seq: 870, link: [0x87; 32].into() };
        let released = Released { head, stamp: 0, past: None };
        Rule::Confirmed(Signable { released, confirmer: Address::ZERO, scope: Some((epoch, 2)), until })
    };
    rule_tx.send_replace(confirmed(4, now + 60_000));
    let at_confirmed = Head { seq: 870, prefix: [0x87; 32], ..tip };
    assert_eq!(signing.history(), Some(at_confirmed), "the newest confirmed seq, under the tip's epoch and turn");
    rule_tx.send_replace(confirmed(3, now + 60_000));
    assert_eq!(signing.history(), None, "a confirmation under another epoch is none under this one");
    rule_tx.send_replace(confirmed(4, now));
    assert_eq!(signing.history(), None, "a confirmation once another set may apply");
    rule_tx.send_replace(confirmed(4, now + 60_000));
    gate.checked(false);
    assert_eq!(signing.history(), None, "nothing before a start check");
}

#[test]
fn the_node_signs_the_published_v2_vectors_byte_for_byte() {
    let vectors: Value = serde_json::from_str(include_str!("../../../wire/tests/vectors.json")).unwrap();
    let key = EnclaveKey::test_key();
    assert_eq!(vectors["signer"].as_str(), Some(key.address_hex().as_str()));
    let signing_for = |v: &Value| {
        let vault: AccountId = v["vault"].as_str().unwrap().parse().unwrap();
        let time = trusted(Arc::new(TestClock::at(NOW)));
        Signing::new(
            Arc::new(EnclaveKey::test_key()),
            v["chain_id"].as_u64().unwrap(),
            vault,
            Duration::from_secs(5),
            time,
        )
    };
    let made_by_the_key = |v: &&Value| v["made"].is_null();
    let mut signed = 0;
    for v in vectors["responses_v2"].as_array().unwrap().iter().filter(made_by_the_key) {
        let head: Head = serde_json::from_value(v["head"].clone()).unwrap();
        let response = engine_wire::Response {
            challenge: engine_wire::parse_challenge(v["challenge"].as_str().unwrap()).unwrap(),
            time_ms: v["time_ms"].as_u64().unwrap(),
            head_seq: v["head_seq"].as_u64().unwrap(),
            status: u16::try_from(v["status"].as_u64().unwrap()).unwrap(),
            method: v["method"].as_str().unwrap(),
            path_and_query: v["path_and_query"].as_str().unwrap(),
            request_body: v["request_body"].as_str().unwrap().as_bytes(),
            body: v["body"].as_str().unwrap().as_bytes(),
        };
        let made = signing_for(v).sign_response_v2(&head, &response).unwrap();
        assert_eq!(made.ecdsa, v["signature"].as_str().unwrap(), "{}", v["name"]);
        signed += 1;
    }
    for v in vectors["connections_v2"].as_array().unwrap().iter().filter(made_by_the_key) {
        let challenge = engine_wire::parse_challenge(v["challenge"].as_str().unwrap()).unwrap();
        let connection = Connection::new(challenge, v["path_and_query"].as_str().unwrap());
        let mut previous = [0; 32];
        for frame in v["frames"].as_array().unwrap() {
            let frame: engine_wire::SignedFrame = serde_json::from_value(frame.clone()).unwrap();
            let sha256: [u8; 32] = Sha256::digest(frame.msg.as_bytes()).into();
            let message = (&sha256, frame.head.as_ref());
            let made = signing_for(v)
                .sign_frame_of_hash(&connection, &previous, (frame.n, frame.time), message, frame.pq.is_some())
                .unwrap();
            assert_eq!(made.sig, frame.sig, "{} frame {}", v["name"], frame.n);
            (previous, signed) = (made.digest, signed + 1);
        }
    }
    assert!(signed >= 6, "the node signed {signed} of the v2 vectors' answers and frames");
}

/// The fixture's v2 answer and frames verify under the pair `hybrid.json` names, over the digests the node signs.
#[test]
fn the_signed_answer_vector_is_the_nodes() {
    let vector: Value = serde_json::from_str(&std::fs::read_to_string(vector_path()).unwrap()).unwrap();
    let key = vector_key();
    assert_eq!(vector["signer"].as_str(), Some(key.address_hex().as_str()));
    assert_eq!(text(&vector["pqKeyId"]), hex0x(&key.pq_public_key().key_id()));
    for (name, head, inner, digest) in vector_entries() {
        let entry = &vector[name];
        for (field, value) in fields(&head, inner, digest) {
            assert_eq!(entry[field], value, "{name}'s {field}");
        }
        let pq = text(&entry["pqSignature"]);
        let ecdsa = text(&entry["signature"]);
        assert_eq!(engine_wire::verify_ecdsa(&key.address(), &digest, &ecdsa), Ok(()), "{name}'s ECDSA half");
        if name == "frame" {
            assert_eq!(pq, "0x", "a frame between chain points carries no ML-DSA half");
        } else {
            let pq = engine_wire::encode_pq_signature(&hex::decode(&pq[2..]).unwrap());
            assert_eq!(engine_wire::verify_pq(key.pq_public_key(), &digest, &pq), Ok(()), "{name}'s ML-DSA half");
        }
    }
}

#[test]
#[ignore = "writes contracts/test/fixtures/signed-answer-v2.json; run once, as ML-DSA signs hedged"]
fn write_the_signed_answer_vector() {
    let key = vector_key();
    let mut vector = serde_json::json!({
        "description": "V2 signed answer vector: an account answer, a stream frame at a chain point and a frame between \
            chain points, each naming signer epoch 1, turn 7 at position 2 and seq 901, where hybrid.json's checkpoint \
            stands, with prefixes 0xa1..a1, 0xb2..b2 and 0xc3..c3. Signed by the node's hybrid signer (ECDSA under test \
            key 0x1234, ML-DSA-65 under the published development seed 0x43..43) for vault 0x11..11 on chain 31337: \
            the answer and the point with both halves, the frame between points with ECDSA alone. Written by \
            engine-node's write_the_signed_answer_vector.",
        "chainId": DEPLOYMENT.chain_id,
        "vault": hex0x(&DEPLOYMENT.vault),
        "epoch": 1,
        "signer": key.address_hex(),
        "pqPublicKey": hex0x(key.pq_public_key().as_bytes()),
        "pqKeyId": hex0x(&key.pq_public_key().key_id()),
    });
    for (name, head, inner, digest) in vector_entries() {
        let (signature, pq) = match name {
            "frame" => (key.sign_chained(digest), "0x".to_owned()),
            _ => {
                let signed = key.sign_hybrid(digest).unwrap();
                (signed.ecdsa, hex0x(&engine_wire::decode_pq_signature(&signed.pq).unwrap()))
            }
        };
        let mut entry: serde_json::Map<String, Value> =
            fields(&head, inner, digest).into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
        entry.insert("signature".into(), signature.into());
        entry.insert("pqSignature".into(), pq.into());
        vector[name] = entry.into();
    }
    std::fs::write(vector_path(), serde_json::to_string_pretty(&vector).unwrap() + "\n").unwrap();
}

// ── Helpers ──

/// The vector's deployment, `hybrid.json`'s.
const DEPLOYMENT: Deployment = Deployment { chain_id: 31_337, vault: [0x11; 20] };

/// The dev config's answer signing by the published mock enclave key, at `NOW`.
fn signing() -> Signing {
    let cfg = dev_config();
    let time = trusted(Arc::new(TestClock::at(NOW)));
    Signing::new(
        Arc::new(EnclaveKey::test_key()),
        cfg.custody.chain_id,
        cfg.custody.vault.parse().unwrap(),
        cfg.api.heartbeat_interval,
        time,
    )
}

/// Serves `GET` of `target` under `CHALLENGE`, with `X-Engine-Version: version` when given.
async fn call(app: &Router, target: &str, version: Option<&str>) -> (StatusCode, HeaderMap, Bytes) {
    let mut request = HttpRequest::builder().method("GET").uri(target).header(CHALLENGE_HEADER, CHALLENGE);
    if let Some(version) = version {
        request = request.header(VERSION_HEADER, version);
    }
    let response = app.clone().oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
    let (status, headers) = (response.status(), response.headers().clone());
    (status, headers, to_bytes(response.into_body(), usize::MAX).await.unwrap())
}

/// Checks `GET /v1/markets`'s answer as a v2 client of the dev deployment would.
fn verify_v2(headers: &HeaderMap, body: &[u8]) -> Result<engine_wire::VerifiedResponseV2, ReceivedError> {
    let value = |name: &str| headers.get(name).map(|value| value.to_str().unwrap());
    let received = engine_wire::Received {
        status: 200,
        signature: value(SIGNATURE_HEADER),
        pq_signature: value(PQ_SIGNATURE_HEADER),
        time: value(TIME_HEADER),
        seq: value(SEQ_HEADER),
        challenge: value(CHALLENGE_HEADER),
        epoch: value(EPOCH_HEADER),
        turn: value(TURN_HEADER),
        position: value(POSITION_HEADER),
        history_seq: value(HISTORY_SEQ_HEADER),
        prefix: value(PREFIX_HEADER),
        body,
    };
    let cfg = dev_config();
    let deployment =
        Deployment { chain_id: cfg.custody.chain_id, vault: cfg.custody.vault.parse::<AccountId>().unwrap().0 };
    let request = SentRequest { method: "GET", path_and_query: "/v1/markets", body: b"" };
    let signer = EnclaveKey::test_key().signer();
    engine_wire::verify_received_v2(&signer, &deployment, &parse(), &request, &received)
}

fn parse() -> [u8; 32] {
    engine_wire::parse_challenge(CHALLENGE).unwrap()
}

/// The vector's key: test scalar 0x1234, with the published development ML-DSA seed, `hybrid.json`'s pair.
fn vector_key() -> EnclaveKey {
    let mut scalar = [0; 32];
    scalar[30..].copy_from_slice(&[0x12, 0x34]);
    EnclaveKey::from_secret(&scalar)
}

fn vector_path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/test/fixtures/signed-answer-v2.json")
}

/// Each entry's name, the head it names, its inner hash and its digest: an account answer, a heartbeat at the
/// connection's first place, a chain point, and a command frame after it, between points.
fn vector_entries() -> [(&'static str, Head, [u8; 32], [u8; 32]); 3] {
    let head = |byte| Head { epoch: 1, turn: 7, position: 2, seq: 901, prefix: [byte; 32] };
    let challenge = [0xc4; 32];
    let response = engine_wire::Response {
        challenge,
        time_ms: 1_800_000_000_500,
        head_seq: 905,
        status: 200,
        method: "GET",
        path_and_query: "/v1/accounts/0x0707070707070707070707070707070707070707",
        request_body: b"",
        body: br#"{"cash":"1000"}"#,
    };
    let answer = (head(0xa1), engine_wire::response_inner(&response));
    let answer_digest = engine_wire::response_digest_v2(&DEPLOYMENT, &answer.0, &response);
    let connection =
        Connection::new(challenge, &format!("/v1/stream?signed=1&version=2&challenge={}", hex::encode(challenge)));
    let frame = |head: &Head, previous: &[u8; 32], n: u64, msg: &str| {
        let (time, sha256) = (1_800_000_000_600 + n, Sha256::digest(msg.as_bytes()).into());
        let inner = engine_wire::frame_inner(&connection, previous, n, time, &sha256);
        (inner, engine_wire::frame_digest_v2_of_hash(&DEPLOYMENT, head, &connection, previous, n, time, &sha256))
    };
    let point_head = head(0xb2);
    let (point_inner, point_digest) = frame(&point_head, &[0; 32], 0, r#"{"type":"heartbeat","head":"905:0"}"#);
    let frame_head = head(0xc3);
    let (frame_inner, frame_digest) = frame(&frame_head, &point_digest, 1, r#"{"offset":"906:0","type":"command"}"#);
    [
        ("answer", answer.0, answer.1, answer_digest),
        ("point", point_head, point_inner, point_digest),
        ("frame", frame_head, frame_inner, frame_digest),
    ]
}

/// An entry's fields as the vector writes them.
fn fields(head: &Head, inner: [u8; 32], digest: [u8; 32]) -> [(&'static str, Value); 7] {
    [
        ("epoch", head.epoch.into()),
        ("turn", head.turn.into()),
        ("position", head.position.into()),
        ("seq", head.seq.into()),
        ("prefix", hex0x(&head.prefix).into()),
        ("inner", hex0x(&inner).into()),
        ("digest", hex0x(&digest).into()),
    ]
}

fn hex0x(bytes: &[u8]) -> String {
    format!("0x{}", hex::encode(bytes))
}

fn text(value: &Value) -> String {
    value.as_str().unwrap().to_owned()
}
