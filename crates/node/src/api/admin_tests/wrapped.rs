//! `engine admin` against a node whose attestation identifies an encryption key. Its calls go wrapped, and the
//! attestation's read and the call share one deadline. A call goes unwrapped only when the attestation identifies no
//! key or answers 404.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

#[tokio::test]
async fn engine_admin_wraps_its_calls_to_a_node_that_requires_wrapped_requests() {
    let node = Node::start("cli-wrapped").await;
    let mut state = node.state.clone();
    let api = crate::config::ApiSection { require_wrapped: true, ..dev_config().api };
    state.limits = Arc::new(ApiLimits::new(&api));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    let (tls, limits) = (node.tls.acceptors.clone(), state.limits.clone());
    tokio::spawn(serve(listener, tls, router(state.clone()), limits, api));
    // An unwrapped read of the operator, which `engine admin` makes before it signs, is refused.
    let app = router(state).layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 9))));
    let read = app.oneshot(HttpRequest::get("/v1/operator").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(read.status(), StatusCode::FORBIDDEN, "an unwrapped read of the operator was served");
    // `engine admin` reads the operator and its nonce, and submits, each wrapped.
    let key = || crate::test_support::dev_operator_env();
    admin::run_with_clock(node.args(&url, &["set-stress-floor", "1"]), key(), || NOW).await.unwrap();
    let logged = admin_entries(&node.entries());
    assert!(matches!(&logged[..], [(_, events)] if events.last() == Some(&Event::AdminApplied)), "{logged:?}");
}

/// The attestation's read and the call share one deadline. A node that answers each slowly therefore fails the call
/// at `CALL_TIMEOUT`, not at twice it, so a caller's budget of calls holds.
#[tokio::test]
async fn engine_admin_reads_the_attestation_and_calls_within_one_deadline() {
    let node = Node::start("cli-deadline").await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    let (tls, limits) = (node.tls.acceptors.clone(), node.state.limits.clone());
    // Each exchange takes three fifths of the deadline, so either alone fits it and the two together do not.
    let slow = |req: axum::extract::Request, next: axum::middleware::Next| async move {
        tokio::time::sleep(admin::CALL_TIMEOUT * 3 / 5).await;
        next.run(req).await
    };
    let app = router(node.state.clone()).layer(axum::middleware::from_fn(slow));
    tokio::spawn(serve(listener, tls, app, limits, dev_config().api));
    let started = std::time::Instant::now();
    let read = admin::call::<Value>(&node.api(&url), axum::http::Method::GET, "/v1/operator", None).await;
    let err = format!("{:#}", read.expect_err("the call outlived its deadline"));
    assert!(err.contains("no answer within"), "{err}");
    assert!(started.elapsed() < admin::CALL_TIMEOUT * 6 / 5, "the call took {:?}", started.elapsed());
}

/// `engine admin` sends a call unwrapped only when the attestation identifies no key or answers 404. Any other failed
/// read of the attestation fails the call before it is sent: another status, a body that is not an attestation, a
/// bundle that does not decode, and a bundle that binds another TLS key than the pinned one.
#[tokio::test]
async fn engine_admin_sends_nothing_when_the_attestation_cannot_be_read_or_binds_another_key() {
    let node = Node::start("cli-attestation-refused").await;
    let mut undecodable = serde_json::to_value(&*node.state.attestation).unwrap();
    undecodable["bundle"] = "0x00".into();
    let answers = [
        ((StatusCode::TOO_MANY_REQUESTS, "slow down".to_owned()), "the attestation: 429 Too Many Requests"),
        ((StatusCode::INTERNAL_SERVER_ERROR, "down".to_owned()), "the attestation: 500 Internal Server Error"),
        ((StatusCode::OK, "not an attestation".to_owned()), "the attestation does not parse"),
        ((StatusCode::OK, undecodable.to_string()), "the attestation's bundle"),
    ];
    for (answer, said) in answers {
        let sent = Arc::new(AtomicUsize::new(0));
        let url = serve_answering(&node, &node.tls, Some(answer), sent.clone()).await;
        let read = admin::call::<Value>(&node.api(&url), axum::http::Method::GET, "/v1/operator", None).await;
        let err = format!("{:#}", read.expect_err("a call after a failed read of the attestation"));
        assert!(err.contains(said), "{said}: {err}");
        assert_eq!(sent.load(Ordering::SeqCst), 0, "{said}: a call was sent");
    }
    // The node's attestation binds its own TLS key, and this listener serves another, which the call pins.
    let other = TlsIdentity::generate().unwrap();
    let sent = Arc::new(AtomicUsize::new(0));
    let url = serve_answering(&node, &other, None, sent.clone()).await;
    let api = NodeApi { url: url.parse().unwrap(), pin: other.public_key_sha256 };
    let read = admin::call::<Value>(&api, axum::http::Method::GET, "/v1/operator", None).await;
    let err = format!("{:#}", read.expect_err("a call to a node whose attestation binds another TLS key"));
    assert!(err.contains("the attestation names the TLS key"), "{err}");
    assert_eq!(sent.load(Ordering::SeqCst), 0, "a call was sent");
}

/// Serves `node`'s API over `tls` on a free loopback port, answering the attestation with `attestation`'s status and
/// body when given, and counting every other request in `sent`. Returns the URL it serves at.
async fn serve_answering(
    node: &Node,
    tls: &TlsIdentity,
    attestation: Option<(StatusCode, String)>,
    sent: Arc<AtomicUsize>,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    let answer = move |req: axum::extract::Request, next: axum::middleware::Next| {
        let (sent, attestation) = (sent.clone(), attestation.clone());
        async move {
            match (req.uri().path(), attestation) {
                ("/v1/attestation", Some((status, body))) => return (status, body).into_response(),
                ("/v1/attestation", None) => {}
                _ => {
                    sent.fetch_add(1, Ordering::SeqCst);
                }
            }
            next.run(req).await
        }
    };
    let app = router(node.state.clone()).layer(axum::middleware::from_fn(answer));
    tokio::spawn(serve(listener, tls.acceptors.clone(), app, node.state.limits.clone(), dev_config().api));
    url
}
