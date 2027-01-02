//! `POST /v1/wrapped`:
//!
//! - A wrapped request runs through the same routes and signing as an unwrapped one. Its answer is wrapped, and its
//!   signature verifies on the plaintext.
//! - A request that does not open is rejected in the clear.
//! - The answer to a `HEAD` request carries no body, whether the request is served or rejected.
//! - A request whose path is a route that a wrapped request may not specify is rejected inside the wrap.
//! - The frozen check and the body limit apply to what a wrapped request carries.
//! - `api.require_wrapped` rejects an unwrapped request to any route that it does not exempt.

use std::net::SocketAddr;

use axum::body::Bytes;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{HeaderMap, Request as HttpRequest};
use engine_wire::wrap::{ClientEnd, DecryptionKey, InnerAnswer, InnerRequest, seeded_rng, wrap};
use engine_wire::{PQ_SIGNATURE_HEADER, SIGNATURE_HEADER};

use super::*;
use crate::api::router;
use crate::api::signing_tests::{call, parse, state, verify};
use crate::config::ApiSection;
use crate::test_support::{TestSequencer, dev_config, scratch_dir};

const CHALLENGE: &str = "8f0e5c2a9b7d41e6a3c0f19d2e84b7c65a1d0e3f9b2c7a48e6d1f05b3a9c2e71";
const ACCOUNT: &str = "0x0707070707070707070707070707070707070707";

#[tokio::test]
async fn a_wrapped_read_is_answered_wrapped_and_verifies_on_the_plaintext() {
    let (_node, app) = node("read", &dev_config().api);
    let (_, _, unwrapped) = call(&app, "GET", "/v1/markets", Some(CHALLENGE), Body::empty()).await;
    let (status, headers, answer) = send(&app, &get("/v1/markets", Some(CHALLENGE)), 1).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[CONTENT_TYPE], "application/octet-stream");
    assert_eq!(headers[CACHE_CONTROL], "no-store");
    assert!(headers.get(SIGNATURE_HEADER).is_none(), "the signature travels inside the wrap");
    let clear = |needle: &[u8]| contains(&answer.bytes, needle);
    assert!(!clear(b"\"markets\"") && !clear(&unwrapped[..16]), "the answer went out in the clear");

    let inner = answer.unwrap();
    assert_eq!(inner.status, 200);
    assert_eq!(inner.body, unwrapped, "the wrapped answer is the unwrapped one");
    let headers = headers_of(&inner);
    assert!(headers.contains_key(PQ_SIGNATURE_HEADER));
    let verified = verify(("GET", "/v1/markets", b""), parse(CHALLENGE), StatusCode::OK, &headers, &inner.body);
    assert_eq!(verified, Ok(()));
}

#[tokio::test]
async fn a_wrapped_head_is_answered_with_no_body_and_verifies() {
    let (_node, app) = node("head", &dev_config().api);
    let head = InnerRequest { method: "HEAD".into(), ..get("/v1/markets", Some(CHALLENGE)) };
    let (status, _, answer) = send(&app, &head, 11).await;
    assert_eq!(status, StatusCode::OK);
    let inner = answer.unwrap();
    assert_eq!(inner.status, 200);
    assert!(inner.body.is_empty(), "a HEAD answer carries no body");
    let verified = verify(("HEAD", "/v1/markets", b""), parse(CHALLENGE), StatusCode::OK, &headers_of(&inner), b"");
    assert_eq!(verified, Ok(()));
}

#[tokio::test]
async fn a_refused_wrapped_head_is_answered_with_no_body() {
    let (_node, app) = node("head-refused", &dev_config().api);
    let head = InnerRequest { method: "HEAD".into(), ..get("/v1/wrapped", None) };
    let inner = send(&app, &head, 12).await.2.unwrap();
    assert_eq!(inner.status, 400);
    assert!(inner.body.is_empty(), "a HEAD answer carries no body: {}", String::from_utf8_lossy(&inner.body));
    let refused_get = send(&app, &get("/v1/wrapped", None), 13).await.2.unwrap();
    assert!(!refused_get.body.is_empty(), "the same refusal of a GET carries its reason");
}

#[tokio::test]
async fn a_wrapped_post_runs_its_body_and_is_signed_over_it() {
    let (_node, app) = node("post", &dev_config().api);
    let body = format!(r#"{{"account":"{ACCOUNT}","amount":"250"}}"#);
    let deposit = InnerRequest { body: body.clone().into_bytes(), ..post("/v1/dev/deposit", Some(CHALLENGE)) };
    let (status, _, answer) = send(&app, &deposit, 2).await;
    assert_eq!(status, StatusCode::OK);
    let inner = answer.unwrap();
    assert_eq!(inner.status, 200, "{}", String::from_utf8_lossy(&inner.body));
    let sent = ("POST", "/v1/dev/deposit", body.as_bytes());
    assert_eq!(verify(sent, parse(CHALLENGE), StatusCode::OK, &headers_of(&inner), &inner.body), Ok(()));
    // The deposit was sequenced: a wrapped read of the account shows its cash.
    let account = send(&app, &get(&format!("/v1/accounts/{ACCOUNT}"), None), 3).await.2.unwrap();
    let read: serde_json::Value = serde_json::from_slice(&account.body).unwrap();
    assert_eq!(read["balance"], "250", "{read}");
}

#[tokio::test]
async fn a_request_that_does_not_open_is_refused_in_the_clear() {
    let (_node, app) = node("unopened", &dev_config().api);
    let other = DecryptionKey::from_seed(&[0x44; 32]);
    let (to_another, _) =
        wrap(other.encryption_key(), Exchange::Request, &get("/v1/markets", None).encode(), &mut seeded_rng([1; 32]))
            .unwrap();
    for (what, body) in [("junk", b"not wrapped".to_vec()), ("a request wrapped to another key", to_another)] {
        let (status, _, refusal) = post_raw(&app, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{what}");
        assert!(String::from_utf8_lossy(&refusal).contains("does not open"), "{what}");
    }
}

#[tokio::test]
async fn a_wrapped_request_may_name_no_route_it_cannot_carry() {
    let (_node, app) = node("refused-routes", &dev_config().api);
    for path in ["/v1/wrapped", "/v1/stream?signed=1", "/v1/archive/manifest", "https://elsewhere/v1/markets", "/v2/x"]
    {
        let inner = send(&app, &get(path, None), 4).await.2.unwrap();
        assert_eq!(inner.status, 400, "{path}");
        assert!(String::from_utf8_lossy(&inner.body).contains("may not name"), "{path}");
    }
    let put = InnerRequest { method: "PUT".into(), ..get("/v1/markets", None) };
    let inner = send(&app, &put, 5).await.2.unwrap();
    assert_eq!(inner.status, 400);
    assert!(String::from_utf8_lossy(&inner.body).contains("GET, HEAD, POST or DELETE"));
}

#[tokio::test]
async fn a_browser_may_not_reach_the_admin_route_wrapped() {
    let (_node, app) = node("admin-origin", &dev_config().api);
    let admin = InnerRequest { body: b"{}".to_vec(), ..post("/v1/admin", None) };
    let key = crate::tee::EnclaveKey::test_key();
    let (wrapped, mut client) =
        wrap(key.decryption_key().encryption_key(), Exchange::Request, &admin.encode(), &mut seeded_rng([11; 32]))
            .unwrap();
    let request = HttpRequest::builder()
        .method("POST")
        .uri(WRAPPED_PATH)
        .header(ORIGIN, "https://console.example")
        .body(Body::from(wrapped))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let answer = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let inner = InnerAnswer::decode(&client.unwrap(&answer).unwrap()).unwrap();
    assert_eq!(inner.status, 403);
    assert!(String::from_utf8_lossy(&inner.body).contains("not open to a browser"));
    // Without an origin, as `engine admin` sends it, the route answers the request itself.
    let answer = send(&app, &admin, 12).await.2.unwrap();
    assert_ne!(answer.status, 403, "{}", String::from_utf8_lossy(&answer.body));
}

#[tokio::test]
async fn the_inner_body_is_held_to_the_body_limit_and_its_wrapping_passes_the_outer_read() {
    let api = dev_config().api;
    let max = api.max_body_bytes.get();
    let (_node, app) = node("limit", &api);
    // Whitespace keeps the JSON valid at any length.
    let padded = |length: usize| {
        let body = format!(r#"{{"account":"{ACCOUNT}","amount":"1"}}"#);
        [body.as_bytes(), &vec![b' '; length - body.len()]].concat()
    };
    let at_limit = InnerRequest { body: padded(max), ..post("/v1/dev/deposit", None) };
    let (status, _, answer) = send(&app, &at_limit, 6).await;
    assert_eq!(status, StatusCode::OK, "the outer read took the wrapping of a body at the limit");
    assert_eq!(answer.unwrap().status, 200);
    let over = InnerRequest { body: padded(max + 1), ..post("/v1/dev/deposit", None) };
    let (status, _, answer) = send(&app, &over, 7).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer.unwrap().status, 413, "the inner body over the limit is refused inside the wrap");
}

#[tokio::test]
async fn a_frozen_node_refuses_a_wrapped_post_inside_and_answers_a_wrapped_read() {
    let dir = scratch_dir("wrapped-frozen");
    let node = TestSequencer::start_legacy(&dir, 16);
    let mut state = state(&node, &dir, &dev_config().api);
    state.limits = Arc::new(ApiLimits::new(&dev_config().api).frozen(true));
    let app = router(state).layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 9))));
    let body = format!(r#"{{"account":"{ACCOUNT}","amount":"1"}}"#).into_bytes();
    let deposit = InnerRequest { body, ..post("/v1/dev/deposit", None) };
    assert_eq!(send(&app, &deposit, 8).await.2.unwrap().status, 503);
    assert_eq!(send(&app, &get("/v1/markets", None), 9).await.2.unwrap().status, 200);
}

#[tokio::test]
async fn require_wrapped_refuses_an_unwrapped_request_but_those_it_exempts() {
    let api = ApiSection { require_wrapped: true, ..dev_config().api };
    let (_node, app) = node("required", &api);
    for path in ["/v1/markets", &format!("/v1/accounts/{ACCOUNT}/nonce")] {
        let (status, _, body) = call(&app, "GET", path, None, Body::empty()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        assert!(String::from_utf8_lossy(&body).contains("/v1/wrapped"), "{path}");
    }
    let exempt = [
        "/v1/attestation",
        "/v1/attestation/collateral",
        "/v1/health",
        "/v1/stream",
        "/v1/admin",
        "/v1/standby/vouch",
        "/v1/archive/none",
    ];
    for path in exempt {
        // Each route answers as it answers any such request, which may be a rejection of its own, but never this one.
        let (status, _, body) = call(&app, "GET", path, None, Body::empty()).await;
        assert!(!String::from_utf8_lossy(&body).contains("/v1/wrapped"), "{path} was refused unwrapped: {status}");
    }
    assert_eq!(send(&app, &get("/v1/markets", None), 10).await.2.unwrap().status, 200);
}

// ── Helpers ──

/// The answer to a wrapped request: the wrapped bytes, and the client's end that opens them.
struct Answer {
    bytes: Bytes,
    client: ClientEnd,
}

impl Answer {
    /// Returns the answer opened at the client's end.
    fn unwrap(mut self) -> InnerAnswer {
        InnerAnswer::decode(&self.client.unwrap(&self.bytes).expect("the answer opens")).expect("an answer")
    }
}

/// Returns `answer`'s headers as a client reads them.
fn headers_of(answer: &InnerAnswer) -> HeaderMap {
    let header = |(name, value): &(String, String)| (name.parse().unwrap(), value.parse().unwrap());
    answer.headers.iter().map(header).collect()
}

/// Returns a sequencer over the dev genesis and its API under `api`, signing with the published mock enclave key.
fn node(name: &str, api: &ApiSection) -> (TestSequencer, Router) {
    let dir = scratch_dir(&format!("wrapped-{name}"));
    let node = TestSequencer::start_legacy(&dir, 16);
    let app = router(state(&node, &dir, api)).layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 9))));
    (node, app)
}

/// Returns a `GET` of `path`, with `challenge` when given.
fn get(path: &str, challenge: Option<&str>) -> InnerRequest {
    InnerRequest {
        method: "GET".into(),
        path: path.into(),
        challenge: challenge.map(str::to_owned),
        version: None,
        body: Vec::new(),
    }
}

/// Returns a `POST` to `path` with no body yet.
fn post(path: &str, challenge: Option<&str>) -> InnerRequest {
    InnerRequest { method: "POST".into(), ..get(path, challenge) }
}

/// Wraps `request` to the published mock enclave's encryption key with a generator seeded from `seed`, and posts it.
async fn send(app: &Router, request: &InnerRequest, seed: u8) -> (StatusCode, HeaderMap, Answer) {
    let key = crate::tee::EnclaveKey::test_key();
    let encryption = key.decryption_key().encryption_key();
    let (wrapped, client) =
        wrap(encryption, Exchange::Request, &request.encode(), &mut seeded_rng([seed; 32])).unwrap();
    let (status, headers, bytes) = post_raw(app, wrapped).await;
    (status, headers, Answer { bytes, client })
}

/// Posts `body` to the wrapped route as it is.
async fn post_raw(app: &Router, body: Vec<u8>) -> (StatusCode, HeaderMap, Bytes) {
    let request = HttpRequest::builder().method("POST").uri(WRAPPED_PATH).body(Body::from(body)).unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let (status, headers) = (response.status(), response.headers().clone());
    (status, headers, to_bytes(response.into_body(), usize::MAX).await.unwrap())
}

/// Returns whether `haystack` holds `needle`.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}
