//! Tests the reissue route. In protocol versions up to `V127`, the sequencer's answer decides the status, and a request
//! it would refuse is answered before it is screened. In `V128` and later, the route logs each request as a compact
//! record or in full, and answers with the outcome that the engine logs.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::Body as HttpBody;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{Request as HttpRequest, StatusCode};
use engine_core::access::{AccessEvidence, AccessReject};
use engine_core::event::{Event, Reject};
use k256::ecdsa::SigningKey;
use tower::ServiceExt;

use super::*;
use crate::api::tests::api_state;

const ACCOUNT: u8 = 1;

fn key(seed: u8) -> SigningKey {
    SigningKey::from_slice(&[seed; 32]).unwrap()
}

fn signed(state: &ApiState, signer: &SigningKey, account: AccountId, nonce: u64, replaces: u64) -> Value {
    let hash = eip712::reissue_hash(&signature_domain(state), account, nonce, replaces);
    json!({ "replaces_expires_at": replaces, "signature": eip712::sign(signer, &hash) })
}

/// The router's status for a post, and the request the sequencer saw, if it saw one. The fake
/// sequencer answers as a log up to `V127` does, and answers the reissue with `outcome`.
async fn post(path: String, body: Value, outcome: Reissue) -> (StatusCode, Option<(AccountId, u64, u64)>) {
    let (state, mut requests) = api_state(true);
    let app = crate::api::router(state).layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 9))));
    let sequencer = tokio::spawn(async move {
        while let Some(request) = requests.recv().await {
            match request {
                Request::ReissueView { reply, .. } => _ = reply.send(ReissueView::Unlogged),
                Request::ReissueWithdrawal { account, nonce, replaces, reply, .. } => {
                    reply.send(outcome).unwrap();
                    return Some((account, nonce, replaces));
                }
                _ => {}
            }
        }
        None
    });
    let request = HttpRequest::post(path)
        .header("content-type", "application/json")
        .body(HttpBody::from(body.to_string()))
        .unwrap();
    let status = app.oneshot(request).await.unwrap().status();
    sequencer.abort();
    (status, sequencer.await.ok().flatten())
}

#[tokio::test]
async fn each_sequencer_answer_maps_to_its_status_through_the_router() {
    let signer = key(ACCOUNT);
    let account = eip712::address(signer.verifying_key());
    let (state, _) = api_state(true);
    let body = signed(&state, &signer, account, 7, 90);
    for (outcome, status) in [
        (Reissue::Queued, StatusCode::OK),
        (Reissue::Unknown, StatusCode::NOT_FOUND),
        (Reissue::Stale { current: 9 }, StatusCode::BAD_REQUEST),
        (Reissue::StillValid { expires_at: 9 }, StatusCode::BAD_REQUEST),
        (Reissue::Refused { reason: AccessReject::AccountSanctioned }, StatusCode::FORBIDDEN),
        (Reissue::Unavailable, StatusCode::SERVICE_UNAVAILABLE),
    ] {
        let path = format!("/v1/accounts/{account}/withdrawals/7/reissue");
        let (got, seen) = post(path, body.clone(), outcome.clone()).await;
        assert_eq!((got, seen), (status, Some((account, 7, 90))), "{outcome:?}");
    }
}

#[tokio::test]
async fn a_request_not_signed_by_the_account_never_reaches_the_sequencer() {
    let owner = key(ACCOUNT);
    let account = eip712::address(owner.verifying_key());
    let (state, _) = api_state(true);
    let path = format!("/v1/accounts/{account}/withdrawals/7/reissue");
    // Another key, another nonce, and another replaced expiry each recover a different signer.
    for body in [
        signed(&state, &key(2), account, 7, 90),
        signed(&state, &owner, account, 8, 90),
        json!({ "replaces_expires_at": 91, "signature": signed(&state, &owner, account, 7, 90)["signature"] }),
    ] {
        let (status, seen) = post(path.clone(), body, Reissue::Queued).await;
        assert_eq!((status, seen), (StatusCode::UNAUTHORIZED, None));
    }
    let (status, seen) = post(path, json!({ "replaces_expires_at": 90 }), Reissue::Queued).await;
    assert_eq!((status, seen), (StatusCode::UNPROCESSABLE_ENTITY, None), "an unsigned body is refused");
}

/// Once access is enforced, a request the sequencer would refuse, for an approval whose latest
/// authorization is still usable or is not the one it replaces, is answered before it is screened:
/// the sequencer is asked only for the account's payouts, never for the reissue.
#[tokio::test]
async fn a_reissue_of_a_usable_or_other_authorization_is_refused_before_it_is_screened() {
    let signer = key(ACCOUNT);
    let account = eip712::address(signer.verifying_key());
    let later = u64::try_from(api_state(true).0.clock.now_ms() / 1_000).unwrap() + 3_600;
    // The latest authorization's expiry, the one the request replaces, and whether the sequencer
    // reads the latest as usable: usable; another than the latest; usable at the last command but
    // expired by the API's clock; and of a retired epoch.
    for (expires_at, replaces, usable_until, status) in [
        (later, later, Some(later), StatusCode::BAD_REQUEST),
        (later, later - 1, Some(later), StatusCode::BAD_REQUEST),
        (1, 1, Some(1), StatusCode::OK),
        (later, later, None, StatusCode::OK),
    ] {
        let (mut state, mut requests) = api_state(true);
        state.protocol = engine_core::protocol::ProtocolVersion::LATEST;
        assert!(state.access_enforced());
        let body = signed(&state, &signer, account, 7, replaces);
        let app = crate::api::router(state).layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 9))));
        let reissues = Arc::new(AtomicUsize::new(0));
        let seen = reissues.clone();
        let sequencer = tokio::spawn(async move {
            while let Some(request) = requests.recv().await {
                match request {
                    Request::ReissueView { reply, .. } => _ = reply.send(ReissueView::Unlogged),
                    Request::AccountPayouts { reply, .. } => _ = reply.send(page(account, expires_at, usable_until)),
                    Request::ReissueWithdrawal { reply, .. } => {
                        seen.fetch_add(1, Ordering::SeqCst);
                        _ = reply.send(Reissue::Queued);
                    }
                    _ => {}
                }
            }
        });
        let request = HttpRequest::post(format!("/v1/accounts/{account}/withdrawals/7/reissue"))
            .header("content-type", "application/json")
            .body(HttpBody::from(body.to_string()))
            .unwrap();
        assert_eq!(app.oneshot(request).await.unwrap().status(), status, "replaces {replaces}");
        sequencer.abort();
        let asked = reissues.load(Ordering::SeqCst);
        assert_eq!(asked, usize::from(status == StatusCode::OK), "replaces {replaces}, usable {usable_until:?}");
    }
}

/// One unpaid approval, nonce 7, whose latest authorization expires at `expires_at`, and is of the
/// latest signer epoch when `usable_until` says so.
fn page(account: AccountId, expires_at: u64, usable_until: Option<u64>) -> crate::sequencer::AccountPayouts {
    let authorization = crate::withdrawals::Authorization {
        signer: AccountId([2; 20]),
        signer_epoch: 1,
        issued_at: 10,
        expires_at,
        checkpoint_seq: 3,
        checkpoint_root: eip712::B256::ZERO,
        siblings: Vec::new(),
    };
    let withdrawal = crate::sequencer::SignedWithdrawal {
        account,
        amount: engine_core::Fixed::from_int(40),
        nonce: 7,
        chain_id: 31_337,
        vault: AccountId([3; 20]),
        signature: String::new(),
        pq_signature: None,
        approved_seq: Some(3),
        authorization: Some(authorization),
    };
    let payout = crate::sequencer::PayoutView {
        nonce: 7,
        amount: withdrawal.amount,
        withdrawal: Some(withdrawal),
        payable_from: None,
        uncapped_from: None,
        reproved: false,
        check: None,
        usable_until,
    };
    crate::sequencer::AccountPayouts { seq: Some(3), loaded: true, payouts: vec![payout], next: None }
}

#[tokio::test]
async fn malformed_addresses_and_nonces_are_json_bad_requests() {
    let signer = key(ACCOUNT);
    let account = eip712::address(signer.verifying_key());
    let (state, _) = api_state(true);
    let body = signed(&state, &signer, account, 7, 0);
    for path in [
        "/v1/accounts/nonsense/withdrawals/7/reissue".to_owned(),
        format!("/v1/accounts/{account}/withdrawals/abc/reissue"),
    ] {
        let (status, seen) = post(path, body.clone(), Reissue::Queued).await;
        assert_eq!((status, seen), (StatusCode::BAD_REQUEST, None));
    }
}

#[tokio::test]
async fn each_logged_outcome_maps_to_its_status() {
    let refused =
        |reason| Reissue::Logged(vec![Event::ReissueRefused { account: AccountId([1; 20]), nonce: 7, reason }]);
    for (outcome, status) in [
        (Reissue::Logged(vec![Event::ReissueQueued { account: AccountId([1; 20]), nonce: 7 }]), StatusCode::OK),
        (refused(Some(Reject::UnknownPayout)), StatusCode::NOT_FOUND),
        (refused(Some(Reject::ReissueStale { current: 9 })), StatusCode::BAD_REQUEST),
        (refused(Some(Reject::AuthorizationUsable { expires_at: 9 })), StatusCode::BAD_REQUEST),
        (refused(Some(Reject::Access { reason: AccessReject::AccountSanctioned })), StatusCode::FORBIDDEN),
        (refused(Some(Reject::RateLimited { tier: None, per_second: 10 })), StatusCode::TOO_MANY_REQUESTS),
        (refused(None), StatusCode::CONFLICT),
        // The horizon guard can reject the command, which then logs no reissue outcome.
        (Reissue::Logged(Vec::new()), StatusCode::SERVICE_UNAVAILABLE),
        (Reissue::Past { wait_ms: 1_500, shared: false }, StatusCode::TOO_MANY_REQUESTS),
        (Reissue::Queued, StatusCode::OK),
        (Reissue::Unknown, StatusCode::NOT_FOUND),
        (Reissue::Unavailable, StatusCode::SERVICE_UNAVAILABLE),
    ] {
        let view = ReissueView::Engine { reason: None, refusal_wait_ms: 0, shared_wait_ms: 0 };
        let (got, logged) = post_logged(view, outcome.clone()).await;
        assert_eq!(got, status, "{outcome:?}");
        assert!(matches!(logged.as_slice(), [(_, Some(_))]), "{outcome:?}: logged in full once {logged:?}");
    }
}

#[tokio::test]
async fn a_request_the_engine_rejects_before_screening_is_logged_as_a_compact_record() {
    let refusal = Some(Reject::ReissueStale { current: 9 });
    let view = ReissueView::Engine { reason: refusal.clone(), refusal_wait_ms: 0, shared_wait_ms: 0 };
    let outcome =
        Reissue::Logged(vec![Event::ReissueRefused { account: AccountId([1; 20]), nonce: 7, reason: refusal }]);
    let (status, logged) = post_logged(view, outcome).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let [(request, None)] = logged.as_slice() else { panic!("one compact record: {logged:?}") };
    let account = eip712::address(key(ACCOUNT).verifying_key());
    assert_eq!(*request, ReissueRequest { account, nonce: 7, replaces_expires_at: 90 });
}

#[tokio::test]
async fn a_compact_record_past_the_refusal_allowance_is_refused_with_nothing_logged() {
    let view = ReissueView::Engine { reason: Some(Reject::UnknownPayout), refusal_wait_ms: 1_500, shared_wait_ms: 0 };
    let (status, logged) = post_logged(view, Reissue::Queued).await;
    assert_eq!((status, logged), (StatusCode::TOO_MANY_REQUESTS, Vec::new()));
}

#[tokio::test]
async fn an_answer_the_sequencer_gives_before_logging_sends_no_request_to_log() {
    for (view, status) in [
        (ReissueView::Unheld, StatusCode::NOT_FOUND),
        (ReissueView::Queued, StatusCode::OK),
        (ReissueView::Unavailable, StatusCode::SERVICE_UNAVAILABLE),
    ] {
        let (got, logged) = post_logged(view.clone(), Reissue::Queued).await;
        assert_eq!((got, logged), (status, Vec::new()), "{view:?}");
    }
}

#[tokio::test]
async fn a_request_over_the_account_s_bucket_is_logged_as_a_compact_record() {
    let account = eip712::address(key(ACCOUNT).verifying_key());
    let view = ReissueView::Engine { reason: None, refusal_wait_ms: 0, shared_wait_ms: 0 };
    let refused = Reissue::Logged(vec![Event::ReissueRefused { account, nonce: 7, reason: None }]);
    // The account's other requests have used up its bucket in the API.
    let spend = |state: &ApiState| while state.limits.check_account_at(account, None).is_ok() {};
    let (status, logged) = post_logged_after(view, refused, spend).await;
    assert_eq!(status, StatusCode::CONFLICT, "the engine found no reason");
    assert!(matches!(logged.as_slice(), [(_, None)]), "one compact record: {logged:?}");
}

#[tokio::test]
async fn a_record_that_the_shared_allowance_turns_away_raises_the_alert() {
    let (logs, _guard) = crate::trusted_time::tests::logs::Logs::capture();
    let alerts = || logs.warnings("api_refusal_allowance_full");
    let refusal = Some(Reject::UnknownPayout);
    // Past the account's own share alone, no alert is raised.
    let own = ReissueView::Engine { reason: refusal.clone(), refusal_wait_ms: 1_000, shared_wait_ms: 0 };
    assert_eq!(post_logged(own, Reissue::Queued).await, (StatusCode::TOO_MANY_REQUESTS, Vec::new()));
    let past = Reissue::Past { wait_ms: 1_000, shared: false };
    let view = ReissueView::Engine { reason: refusal.clone(), refusal_wait_ms: 0, shared_wait_ms: 0 };
    assert_eq!(post_logged(view.clone(), past).await.0, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(alerts(), 0);
    // The shared allowance turns the record away, in the API's view or at the record's timestamp.
    let shared = ReissueView::Engine { reason: refusal, refusal_wait_ms: 1_000, shared_wait_ms: 1_000 };
    assert_eq!(post_logged(shared, Reissue::Queued).await, (StatusCode::TOO_MANY_REQUESTS, Vec::new()));
    let past = Reissue::Past { wait_ms: 1_000, shared: true };
    assert_eq!(post_logged(view, past).await.0, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(alerts(), 2);
}

/// Posts account `ACCOUNT`'s reissue of payout nonce 7 replacing expiry 90, to a log in protocol version `V128` or
/// later. The fake sequencer answers the view with `view` and each request to log with `outcome`. Returns the status
/// and each request sent to be logged, with whether it carried screening evidence.
async fn post_logged(view: ReissueView, outcome: Reissue) -> (StatusCode, Vec<(ReissueRequest, Option<()>)>) {
    post_logged_after(view, outcome, |_| {}).await
}

/// `post_logged`, after `prepare` has acted on the API's state.
async fn post_logged_after(
    view: ReissueView,
    outcome: Reissue,
    prepare: impl FnOnce(&ApiState),
) -> (StatusCode, Vec<(ReissueRequest, Option<()>)>) {
    let signer = key(ACCOUNT);
    let account = eip712::address(signer.verifying_key());
    let (state, mut requests) = api_state(true);
    prepare(&state);
    let body = signed(&state, &signer, account, 7, 90);
    let app = crate::api::router(state).layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 9))));
    let logged = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sent = logged.clone();
    let sequencer = tokio::spawn(async move {
        while let Some(request) = requests.recv().await {
            match request {
                Request::ReissueView { reply, .. } => _ = reply.send(view.clone()),
                // The tier's request rate is read from the engine, which sets none here.
                Request::Query(query) => query(&engine_core::Engine::new()),
                Request::LogReissue { request, evidence, reply } => {
                    let screened = evidence.map(|evidence| assert!(matches!(evidence, AccessEvidence::Failed { .. })));
                    sent.lock().unwrap().push((request, screened));
                    reply.send(outcome.clone()).unwrap();
                }
                _ => {}
            }
        }
    });
    let request = HttpRequest::post(format!("/v1/accounts/{account}/withdrawals/7/reissue"))
        .header("content-type", "application/json")
        .body(HttpBody::from(body.to_string()))
        .unwrap();
    let status = app.oneshot(request).await.unwrap().status();
    sequencer.abort();
    let logged = logged.lock().unwrap().clone();
    (status, logged)
}
