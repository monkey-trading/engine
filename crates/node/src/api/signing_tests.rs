//! Signed answers: what the response signatures cover, which responses carry them, the time they
//! carry, that a response verifies only with its ML-DSA half, and that the node's ECDSA signatures
//! are the published vectors' byte for byte, and its ML-DSA ones verify under the vectors' key.

use super::*;
use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::path::Path;

use axum::body::{Body, Bytes, to_bytes};
use axum::extract::connect_info::MockConnectInfo;
use axum::http::header::{ACCESS_CONTROL_ALLOW_ORIGIN, ACCESS_CONTROL_EXPOSE_HEADERS, CACHE_CONTROL, ORIGIN};
use axum::http::{HeaderMap, Request as HttpRequest};
use engine_wire::{
    CHALLENGE_HEADER, Connection, Deployment, Error, FrameVerifier, MAX_HEARTBEAT_INTERVAL_MS, PQ_SIGNATURE_HEADER,
    SEQ_HEADER, SIGNATURE_HEADER, SignedFrame, Signer, TIME_HEADER, verify_response,
};
use governor::Quota;
use governor::clock::DefaultClock;
use tower::ServiceExt;

use crate::clock::Clock;
use crate::clock::test_clock::TestClock;
use crate::config::RateLimit;
use crate::history::INDEX_FILE;
use crate::tee::{AttestationBundle, EnclaveKey, MockAttestor, attest_bundle};
use crate::test_support::{TestSequencer, dev_config, sample_around, scratch_dir, signing_with, trusted};
use crate::trusted_time::{NO_SAMPLE_GRACE, TrustedClock};

const CHALLENGE: &str = "8f0e5c2a9b7d41e6a3c0f19d2e84b7c65a1d0e3f9b2c7a48e6d1f05b3a9c2e71";
/// The time the API reads, and signs answers with, in these tests: Wed 28 Oct 2026 00:00 UTC.
const NOW: Millis = 1_793_145_600_000;
const VECTORS: &str = include_str!("../../../wire/tests/vectors.json");

#[tokio::test]
async fn a_read_is_signed_over_its_request_challenge_time_and_log_head() {
    let (node, app) = node("read", &dev_config().api);
    let target = "/v1/markets?view=all";
    let (status, headers, body) = call(&app, "GET", target, Some(CHALLENGE), Body::empty()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[CHALLENGE_HEADER], CHALLENGE);
    assert_eq!(headers[CACHE_CONTROL], "no-store");
    assert_eq!(headers[TIME_HEADER], NOW.to_string());
    let head = node.manifest.borrow().flushed.expect("genesis is in the log").seq;
    assert_eq!(headers[SEQ_HEADER], head.to_string());
    let challenge = parse(CHALLENGE);
    assert_eq!(verify(("GET", target, b""), challenge, status, &headers, &body), Ok(()));

    let mut altered = body.to_vec();
    altered[1] ^= 1;
    for (what, sent, challenge, body) in [
        ("body", ("GET", target, &b""[..]), challenge, &altered[..]),
        ("request body", ("GET", target, &b"{}"[..]), challenge, &body[..]),
        ("challenge", ("GET", target, &b""[..]), [0xc5; 32], &body[..]),
        ("query", ("GET", "/v1/markets", &b""[..]), challenge, &body[..]),
        ("method", ("POST", target, &b""[..]), challenge, &body[..]),
    ] {
        assert_eq!(
            verify(sent, challenge, status, &headers, body),
            Err(Error::WrongSigner),
            "the response verified under another {what}"
        );
    }
    assert_eq!(
        verify(("GET", target, b""), challenge, StatusCode::NOT_FOUND, &headers, &body),
        Err(Error::WrongSigner),
        "the response verified under another status"
    );
}

#[tokio::test]
async fn the_house_state_is_signed_and_answers_the_seq_the_parameters_and_the_checkpoint() {
    let (node, app) = node("house-state", &dev_config().api);
    let (status, headers, body) = call(&app, "GET", "/v1/house/state", Some(CHALLENGE), Body::empty()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(verify(("GET", "/v1/house/state", b""), parse(CHALLENGE), status, &headers, &body), Ok(()));
    let state: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let head = node.manifest.borrow().flushed.expect("genesis is in the log").seq;
    assert_eq!(state["seq"], head, "the answer is read at the log head the signature names");
    let params = state["params"].as_object().expect("genesis set the parameters");
    for field in ["seq", "profit_fee_bps", "closeout_level_bps", "house_total_cap_bps", "stress_levels"] {
        assert!(params.contains_key(field), "params lacks {field}: {state}");
    }
    assert!(params["seq"].as_u64().is_some_and(|set_at| set_at <= head), "{state}");
    let checkpoint = state["checkpoint"].as_object().expect("the dev log has checkpointed");
    assert_eq!(checkpoint["type"], "checkpoint");
    assert!(checkpoint["offset"].as_str().is_some_and(|offset| offset.contains(':')), "{state}");
    for field in ["seq", "root", "signature", "signer"] {
        assert!(checkpoint.contains_key(field), "checkpoint lacks {field}: {state}");
    }
}

#[tokio::test]
async fn a_response_is_signed_over_the_request_body_it_answers() {
    let (_node, app) = node("request-body", &dev_config().api);
    let sent = br#"{"account":"0x0707070707070707070707070707070707070707","amount":"oops"}"#;
    let (status, headers, body) = call(&app, "POST", "/v1/withdrawals", Some(CHALLENGE), Body::from(&sent[..])).await;
    assert!(status.is_client_error(), "{status}");
    assert_eq!(verify(("POST", "/v1/withdrawals", sent), parse(CHALLENGE), status, &headers, &body), Ok(()));
    // The same answer for a substituted body, under the same request line and challenge.
    let other = br#"{"account":"0x0808080808080808080808080808080808080808","amount":"oops"}"#;
    assert_eq!(
        verify(("POST", "/v1/withdrawals", other), parse(CHALLENGE), status, &headers, &body),
        Err(Error::WrongSigner)
    );
}

#[tokio::test]
async fn a_request_without_a_challenge_is_answered_under_zero_bytes_and_an_uppercase_one_is_echoed_in_lowercase() {
    let (_node, app) = node("no-challenge", &dev_config().api);
    let (status, headers, body) = call(&app, "GET", "/v1/house", None, Body::empty()).await;
    assert_eq!(headers[CHALLENGE_HEADER], "0".repeat(64));
    assert_eq!(verify(("GET", "/v1/house", b""), [0; 32], status, &headers, &body), Ok(()));

    let upper = CHALLENGE.to_uppercase();
    let (status, headers, body) = call(&app, "GET", "/v1/house", Some(&upper), Body::empty()).await;
    assert_eq!(headers[CHALLENGE_HEADER], CHALLENGE);
    assert_eq!(verify(("GET", "/v1/house", b""), parse(CHALLENGE), status, &headers, &body), Ok(()));
}

#[tokio::test]
async fn a_malformed_challenge_gets_an_unsigned_400() {
    let (_node, app) = node("bad-challenge", &dev_config().api);
    for bad in [&CHALLENGE[1..], &format!("{CHALLENGE}0"), &format!("0x{}", &CHALLENGE[2..]), &"zz".repeat(32), ""] {
        let (status, headers, _) = call(&app, "GET", "/v1/markets", Some(bad), Body::empty()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad:?}");
        assert!(!headers.contains_key(SIGNATURE_HEADER) && !headers.contains_key(PQ_SIGNATURE_HEADER), "{bad:?}");
    }
}

#[tokio::test]
async fn an_answer_verifies_only_with_the_ml_dsa_half_its_identity_names() {
    let (_node, app) = node("hybrid", &dev_config().api);
    let (status, headers, body) = call(&app, "GET", "/v1/markets", Some(CHALLENGE), Body::empty()).await;
    let (_, other_headers, _) = call(&app, "GET", "/v1/house", Some(CHALLENGE), Body::empty()).await;
    let sent = ("GET", "/v1/markets", &b""[..]);
    assert_eq!(verify(sent, parse(CHALLENGE), status, &headers, &body), Ok(()));
    let pq = headers[PQ_SIGNATURE_HEADER].to_str().unwrap().to_owned();
    assert_eq!(pq.len(), 4412);
    let mut altered = pq.clone().into_bytes();
    altered[0] = if altered[0] == b'A' { b'B' } else { b'A' };
    let with_pq = |pq: Option<&str>| {
        let mut changed = headers.clone();
        changed.remove(PQ_SIGNATURE_HEADER);
        if let Some(pq) = pq {
            changed.insert(PQ_SIGNATURE_HEADER, pq.parse().unwrap());
        }
        changed
    };
    for (what, changed, error) in [
        ("stripped", with_pq(None), Error::MissingPqSignature),
        ("altered", with_pq(Some(std::str::from_utf8(&altered).unwrap())), Error::WrongPqSigner),
        (
            "swapped from another answer",
            with_pq(other_headers[PQ_SIGNATURE_HEADER].to_str().ok()),
            Error::WrongPqSigner,
        ),
        ("truncated", with_pq(Some(&pq[4..])), Error::MalformedPqSignature),
    ] {
        assert_eq!(verify(sent, parse(CHALLENGE), status, &changed, &body), Err(error), "an ML-DSA half {what}");
    }
}

#[tokio::test]
async fn error_responses_from_handlers_and_the_router_are_signed() {
    let (_node, app) = node("errors", &dev_config().api);
    for (method, target, expected) in [
        ("GET", "/v1/accounts/not-an-address", StatusCode::BAD_REQUEST),
        ("GET", "/v1/accounts/0x0707070707070707070707070707070707070707", StatusCode::NOT_FOUND),
        ("GET", "/v1/no-such-route", StatusCode::NOT_FOUND),
        ("POST", "/v1/markets", StatusCode::METHOD_NOT_ALLOWED),
    ] {
        let (status, headers, sent) = call(&app, method, target, Some(CHALLENGE), Body::empty()).await;
        assert_eq!(status, expected, "{method} {target}");
        let verified = verify((method, target, b""), parse(CHALLENGE), status, &headers, &sent);
        assert_eq!(verified, Ok(()), "{method} {target}");
        assert_eq!(headers[CACHE_CONTROL], "no-store", "{method} {target}");
    }
}

#[tokio::test]
async fn self_authenticating_routes_and_refusals_outside_the_signer_carry_no_signature() {
    let mut api = dev_config().api;
    let six = NonZeroU32::new(6).unwrap();
    api.per_ip = RateLimit { per_second: six, burst: six };
    let (_node, app) = node("unsigned", &api);
    for target in ["/v1/health", "/v1/attestation", "/v1/attestation/collateral", "/v1/archive/manifest.json"] {
        let (_, headers, _) = call(&app, "GET", target, Some(CHALLENGE), Body::empty()).await;
        assert!(!headers.contains_key(SIGNATURE_HEADER) && !headers.contains_key(PQ_SIGNATURE_HEADER), "{target}");
    }
    // The body read refuses an oversized body before the signer sees the request.
    let too_large = Body::from(vec![b' '; api.max_body_bytes.get() + 1]);
    let (status, headers, _) = call(&app, "POST", "/v1/orders", Some(CHALLENGE), too_large).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(!headers.contains_key(SIGNATURE_HEADER));
    let (status, headers, _) = call(&app, "GET", "/v1/markets", Some(CHALLENGE), Body::empty()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers.contains_key(SIGNATURE_HEADER));
    // The six requests above spent the burst; the limiter refuses the seventh before it is signed.
    let (status, headers, _) = call(&app, "GET", "/v1/markets", Some(CHALLENGE), Body::empty()).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(!headers.contains_key(SIGNATURE_HEADER));
}

#[tokio::test]
async fn a_head_request_is_signed_over_the_empty_body_it_sends() {
    let (_node, app) = node("head", &dev_config().api);
    let (status, headers, body) = call(&app, "HEAD", "/v1/markets", Some(CHALLENGE), Body::empty()).await;
    assert_eq!((status, body.len()), (StatusCode::OK, 0));
    assert_eq!(verify(("HEAD", "/v1/markets", b""), parse(CHALLENGE), status, &headers, &body), Ok(()));
    let (_, _, get) = call(&app, "GET", "/v1/markets", Some(CHALLENGE), Body::empty()).await;
    let verified = verify(("HEAD", "/v1/markets", b""), parse(CHALLENGE), status, &headers, &get);
    assert_eq!(verified, Err(Error::WrongSigner));
}

#[tokio::test]
async fn a_listed_origin_can_read_a_signed_answer_and_gets_its_preflight_unsigned_with_no_body() {
    let mut api = dev_config().api;
    let origin = "http://localhost:3000";
    api.allowed_origins = vec![origin.to_owned()];
    let (_node, app) = node("origins", &api);
    let send = |method: &str, extra: Option<(&'static str, &'static str)>| {
        let mut request = HttpRequest::builder().method(method).uri("/v1/markets").header(ORIGIN, origin);
        request = request.header(CHALLENGE_HEADER, CHALLENGE);
        if let Some((name, value)) = extra {
            request = request.header(name, value);
        }
        app.clone().oneshot(request.body(Body::empty()).unwrap())
    };
    let response = send("GET", None).await.unwrap();
    let (status, headers) = (response.status(), response.headers().clone());
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(headers[ACCESS_CONTROL_ALLOW_ORIGIN], origin);
    let exposed = headers[ACCESS_CONTROL_EXPOSE_HEADERS].to_str().unwrap().to_ascii_lowercase();
    for name in [SIGNATURE_HEADER, PQ_SIGNATURE_HEADER, TIME_HEADER, SEQ_HEADER, CHALLENGE_HEADER] {
        assert!(exposed.split(", ").any(|exposed| exposed == name), "{name} is not exposed: {exposed}");
    }
    assert_eq!(verify(("GET", "/v1/markets", b""), parse(CHALLENGE), status, &headers, &body), Ok(()));
    assert_eq!(headers[CACHE_CONTROL], "no-store");

    let preflight = send("OPTIONS", Some(("access-control-request-method", "GET"))).await.unwrap();
    assert_eq!(preflight.status(), StatusCode::NO_CONTENT);
    assert!(!preflight.headers().contains_key(SIGNATURE_HEADER));
    assert!(to_bytes(preflight.into_body(), usize::MAX).await.unwrap().is_empty());
}

#[tokio::test]
async fn an_answer_is_signed_at_the_host_clock_only_while_trusted_time_bounds_it() {
    let dir = scratch_dir("signing-trusted-time");
    let node = TestSequencer::start_legacy(&dir, 16);
    let clock = Arc::new(TestClock::at(NOW));
    let (samples, latest) = watch::channel(None);
    let mut state = state(&node, &dir, &dev_config().api);
    state.signing = signing_with(TrustedClock::new(clock.clone(), latest, dev_config().time.max_drift));
    let app = router(state).layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 9))));
    // Every status the signer signs goes out unsigned without a time to sign it at.
    let unsigned = async |when: &str| {
        for (target, expected) in [("/v1/markets", StatusCode::OK), ("/v1/no-such-route", StatusCode::NOT_FOUND)] {
            let (status, headers, _) = call(&app, "GET", target, Some(CHALLENGE), Body::empty()).await;
            assert_eq!(status, expected, "{when}: {target}");
            for name in [SIGNATURE_HEADER, PQ_SIGNATURE_HEADER, TIME_HEADER, SEQ_HEADER, CHALLENGE_HEADER] {
                assert!(!headers.contains_key(name), "{when}: {target} carries {name}");
            }
            assert_eq!(headers[CACHE_CONTROL], "no-store", "{when}: {target}");
        }
    };
    let signed_at = async |ms: Millis| {
        let (status, headers, body) = call(&app, "GET", "/v1/markets", Some(CHALLENGE), Body::empty()).await;
        assert_eq!(headers[TIME_HEADER], ms.to_string());
        assert_eq!(verify(("GET", "/v1/markets", b""), parse(CHALLENGE), status, &headers, &body), Ok(()));
    };
    unsigned("before the first sample").await;
    samples.send_replace(Some(sample_around(clock.as_ref())));
    signed_at(NOW).await;
    // The sample allows NOW ± 1s, and the dev bound is 15s: the host's reading within 14s is signed.
    clock.skew(14_000);
    signed_at(NOW + 14_000).await;
    for skew in [14_001, -14_001, 3_600_000] {
        clock.skew(skew);
        unsigned(&format!("the host clock skewed {skew}ms")).await;
    }
    clock.skew(0);
    clock.advance(NO_SAMPLE_GRACE + Duration::from_millis(1));
    unsigned("a sample older than the grace").await;
    samples.send_replace(Some(sample_around(clock.as_ref())));
    signed_at(clock.now_ms()).await;
}

#[test]
fn the_node_signs_the_published_vectors_byte_for_byte() {
    let vectors: serde_json::Value = serde_json::from_str(VECTORS).unwrap();
    let key = EnclaveKey::test_key();
    assert_eq!(vectors["signer"].as_str(), Some(key.address_hex().as_str()));
    assert_eq!(vectors["pq_public_key"].as_str(), Some(&key.pq_public_key().to_base64()[..]));
    let signer = Signer::hybrid(key.address(), key.pq_public_key().clone());
    let signing_for = |v: &serde_json::Value| {
        let vault: AccountId = v["vault"].as_str().unwrap().parse().unwrap();
        let chain_id = v["chain_id"].as_u64().unwrap();
        let time = trusted(Arc::new(TestClock::default()));
        Signing::new(Arc::new(EnclaveKey::test_key()), chain_id, vault, Duration::from_secs(5), time)
    };
    let valid = |v: &&serde_json::Value| v["error"].is_null();
    let responses = vectors["responses"].as_array().unwrap();
    for v in responses.iter().filter(valid) {
        let response = engine_wire::Response {
            challenge: parse(v["challenge"].as_str().unwrap()),
            time_ms: v["time_ms"].as_u64().unwrap(),
            head_seq: v["head_seq"].as_u64().unwrap(),
            status: u16::try_from(v["status"].as_u64().unwrap()).unwrap(),
            method: v["method"].as_str().unwrap(),
            path_and_query: v["path_and_query"].as_str().unwrap(),
            request_body: v["request_body"].as_str().unwrap().as_bytes(),
            body: v["body"].as_str().unwrap().as_bytes(),
        };
        let signed = signing_for(v).sign_response(&response).unwrap();
        assert_eq!(signed.ecdsa, v["signature"].as_str().unwrap(), "{}", v["name"]);
        // The ML-DSA half is hedged, so it verifies rather than repeats the vector's bytes.
        let vault: AccountId = v["vault"].as_str().unwrap().parse().unwrap();
        let deployment = Deployment { chain_id: v["chain_id"].as_u64().unwrap(), vault: vault.0 };
        assert_eq!(
            verify_response(&signer, &deployment, &response, &signed.ecdsa, Some(&signed.pq)),
            Ok(()),
            "{}",
            v["name"]
        );
    }
    let connections = vectors["connections"].as_array().unwrap();
    let mut frames = 0;
    for v in connections.iter().filter(valid) {
        let connection =
            Connection::new(parse(v["challenge"].as_str().unwrap()), v["path_and_query"].as_str().unwrap());
        let mut previous = [0; 32];
        let vault: AccountId = v["vault"].as_str().unwrap().parse().unwrap();
        let deployment = Deployment { chain_id: v["chain_id"].as_u64().unwrap(), vault: vault.0 };
        let mut verifier = FrameVerifier::new(signer.clone(), deployment, connection, MAX_HEARTBEAT_INTERVAL_MS);
        for frame in v["frames"].as_array().unwrap() {
            let frame: SignedFrame = serde_json::from_value(frame.clone()).unwrap();
            let (place, point) = ((frame.n, frame.time), frame.pq.is_some());
            let signed = signing_for(v).sign_frame(&connection, &previous, place, &frame.msg, point).unwrap();
            assert_eq!(signed.sig, frame.sig, "{} frame {}", v["name"], frame.n);
            // The ML-DSA half is hedged, so it verifies at the vector's points rather than repeats them.
            let made = SignedFrame { pq: signed.pq, ..frame.clone() };
            assert_eq!(verifier.verify(&made, 0), Ok(()), "{} frame {}", v["name"], frame.n);
            assert_eq!(made.pq.is_some(), point, "{} frame {}", v["name"], frame.n);
            (previous, frames) = (signed.digest, frames + 1);
        }
    }
    assert!(responses.iter().filter(valid).count() >= 3 && frames >= 3);
}

/// A bare chain point is signed whatever trusted time shows, but never while the liveness rule's fence
/// stops the enclave.
#[test]
fn a_fenced_enclave_signs_no_bare_point() {
    let key = Arc::new(EnclaveKey::test_key());
    let (gate, cfg) = (crate::liveness::Gate::default(), dev_config());
    let time = trusted(Arc::new(TestClock::default()));
    let signing =
        Signing::new(key, cfg.custody.chain_id, cfg.custody.vault.parse().unwrap(), cfg.api.heartbeat_interval, time);
    let signing =
        signing.with_liveness(gate.clone(), tokio::sync::watch::channel(None).1, tokio::sync::watch::channel(None).1);
    assert!(signing.sign_point([7; 32]).expect("an open gate signs").is_ok());
    gate.fence(true);
    assert!(signing.sign_point([7; 32]).is_none(), "the fence stops it");
    gate.fence(false);
    assert!(signing.sign_point([7; 32]).is_some());
}

// ── Helpers ──

/// A sequencer over the dev genesis, and its API answering, and signing, at `NOW` under `api`'s
/// bursts, which refill hourly, so only the burst counts however long the requests take.
fn node(name: &str, api: &crate::config::ApiSection) -> (TestSequencer, Router) {
    let dir = scratch_dir(&format!("signing-{name}"));
    let node = TestSequencer::start_legacy(&dir, 16);
    let app = router(state(&node, &dir, api)).layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 9))));
    (node, app)
}

pub(super) fn state(node: &TestSequencer, dir: &Path, api: &crate::config::ApiSection) -> ApiState {
    let bundle = AttestationBundle {
        enclave_address: EnclaveKey::test_key().address(),
        config_sha256: [0; 32],
        tls_public_key_sha256: [0; 32],
        encryption_key: None,
        pq_public_key: None,
    };
    ApiState {
        protocol: engine_core::protocol::ProtocolVersion::V23,
        access: None,
        tx: node.tx.clone(),
        stream: node.stream.clone(),
        attestation: Arc::new(attest_bundle(&MockAttestor, &bundle).unwrap()),
        auth: ClientAuth::Unsigned,
        operator: dev_config().operator().unwrap(),
        mock_custody: true,
        payouts_enabled: true,
        clock: Arc::new(TestClock::at(NOW)),
        log_dir: dir.to_owned(),
        daily_snapshots: None,
        manifest: node.manifest.clone(),
        backfills: Arc::new(Semaphore::new(MAX_BACKFILLS)),
        limits: Arc::new(ApiLimits::with_quota(api, hourly, DefaultClock::default())),
        history: Reader::new(dir.join(INDEX_FILE), watch::channel(true).1),
        marks: crate::test_support::marks_reader(),
        stats: crate::test_support::stats(),
        minter_schedule: None,
        staking_terms: None,
        status: Default::default(),
        collateral: None,
        listing: Default::default(),
        archive_objects: None,
        operators: None,
        operator_hostname: None,
        signing: signing_with(trusted(Arc::new(TestClock::at(NOW)))),
    }
}

/// Serves one request, with `challenge` as its `X-Engine-Challenge` when given: the status, the
/// headers, and the body as sent.
pub(super) async fn call(
    app: &Router,
    method: &str,
    target: &str,
    challenge: Option<&str>,
    body: Body,
) -> (StatusCode, HeaderMap, Bytes) {
    let mut request = HttpRequest::builder().method(method).uri(target).header("content-type", "application/json");
    if let Some(challenge) = challenge {
        request = request.header(CHALLENGE_HEADER, challenge);
    }
    let response = app.clone().oneshot(request.body(body).unwrap()).await.unwrap();
    let (status, headers) = (response.status(), response.headers().clone());
    (status, headers, to_bytes(response.into_body(), usize::MAX).await.unwrap())
}

/// Verifies a response's `X-Engine-*` headers as a client of the dev deployment that sent `sent`,
/// its method, path and query, and body, with `challenge` would, against the published mock
/// enclave key.
pub(super) fn verify(
    sent: (&str, &str, &[u8]),
    challenge: [u8; 32],
    status: StatusCode,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<(), Error> {
    let (method, target, request_body) = sent;
    let header = |name: &str| headers.get(name).unwrap_or_else(|| panic!("no {name}")).to_str().unwrap().to_owned();
    let response = engine_wire::Response {
        challenge,
        time_ms: header(TIME_HEADER).parse().unwrap(),
        head_seq: header(SEQ_HEADER).parse().unwrap(),
        status: status.as_u16(),
        method,
        path_and_query: target,
        request_body,
        body,
    };
    let cfg = dev_config();
    let deployment =
        Deployment { chain_id: cfg.custody.chain_id, vault: cfg.custody.vault.parse::<AccountId>().unwrap().0 };
    let key = EnclaveKey::test_key();
    let signer = Signer::hybrid(key.address(), key.pq_public_key().clone());
    let pq = headers.get(PQ_SIGNATURE_HEADER).map(|value| value.to_str().unwrap().to_owned());
    verify_response(&signer, &deployment, &response, &header(SIGNATURE_HEADER), pq.as_deref())
}

fn hourly(rate: RateLimit) -> Quota {
    Quota::with_period(Duration::from_secs(3600)).unwrap().allow_burst(rate.burst)
}

pub(super) fn parse(challenge: &str) -> [u8; 32] {
    engine_wire::parse_challenge(challenge).unwrap()
}
