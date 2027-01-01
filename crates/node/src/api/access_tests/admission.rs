//! Tests API admission in protocol version `V126` and later. A never-credited signer's first request can only be a
//! declaration, and its order is logged as rejected. No client can take the whole budget for those declarations,
//! however many fresh keys it signs with. Declarations cannot take every screening slot from orders. An expired
//! request and a request that finds no screening slot both reach the log and use their nonces.

use std::num::NonZeroU32;

use axum::http::Method;

use super::pre_deposit_budgets::send;
use super::*;
use crate::trusted_time::tests::logs::Logs;

#[tokio::test]
async fn fresh_signers_declare_with_no_deposit_and_within_their_client_share_and_their_orders_are_logged_refused() {
    let mut node = Node::start("access-initial-budget", true).await;
    let mut config = dev_config().api;
    let budget = |burst| Budget { per_minute: NonZeroU32::MIN, burst: NonZeroU32::new(burst).unwrap() };
    config.fresh_accounts = FreshAccountBudgets { shared: budget(2), per_client: budget(1) };
    node.state.limits = Arc::new(ApiLimits::with_quota(
        &config,
        |rate| governor::Quota::per_hour(rate.per_second).allow_burst(rate.burst),
        governor::clock::DefaultClock::default(),
    ));
    let request = |seed, nonce, expires_at| {
        let client = key(seed);
        let account = eip712::address(client.verifying_key());
        let class = EligibilityClass::Professional;
        let hash = eip712::eligibility_hash(&eip712::domain(31_337, VAULT), account, class, nonce, expires_at);
        EligibilityRequest {
            account,
            class,
            auth: RequestAuth { nonce, expires_at, signature: eip712::sign(&client, &hash), pq: None },
        }
    };
    let declare_signed = |client: u8, seed, nonce, expires_at| {
        let peer = Some(Extension(ConnectInfo(SocketAddr::from(([203, 0, 113, client], 9)))));
        crate::api::attest_eligibility(State(node.state.clone()), peer, Json(request(seed, nonce, expires_at)))
    };
    let declare = |client, seed| declare_signed(client, seed, 0, NOW + 60_000);
    let (entries, queries) = (settled_entries(&node).await, node.source.lock().unwrap().requests.len());
    let (status, body) = node.post("/v1/orders", order(&key(5), 0)).await;
    assert_eq!((status, &body["error"]), (StatusCode::FORBIDDEN, &json!("account has never been credited")));
    assert_eq!(settled_entries(&node).await, entries + 1, "a never-credited order is logged as a compact refusal");
    assert_eq!(node.source.lock().unwrap().requests.len(), queries, "and never reaches the paid source");
    let first = declare(1, 1).await.unwrap();
    assert!(matches!(first.0.as_slice(), [Event::EligibilityAttested { .. }]));
    let before = settled_entries(&node).await;
    // Over its client's share, a declaration is rejected at the door, and nothing is logged.
    assert!(matches!(declare(1, 2).await, Err(crate::api::ApiError::SetupLimited(_))), "over its share");
    assert_eq!(settled_entries(&node).await, before);
    // A repeat declaration reaches the log in full, and the engine rejects it, using its nonce.
    let again = declare_signed(2, 1, 1, NOW + 60_000).await.unwrap();
    let refused = &Event::EligibilityRejected {
        account: eip712::address(key(1).verifying_key()),
        reason: engine_core::event::Reject::Access { reason: engine_core::access::AccessReject::AlreadyAttested },
    };
    assert_eq!(again.0.as_slice(), std::slice::from_ref(refused));
    // The API's shared budget is out. The next declaration is logged as a compact refusal, which the engine logs
    // with no reason while its own setup budget still contains a token, so the client may send it again.
    let shared = declare(3, 4).await;
    assert!(matches!(shared, Err(crate::api::ApiError::Conflict(_))), "{:?}", shared.err());
    assert_eq!(settled_entries(&node).await, before + 2);
    for seed in [2, 4] {
        let account = eip712::address(key(seed).verifying_key());
        assert_eq!(
            node.state
                .query(move |engine| (engine.next_request_nonce(account), engine.eligibility(account)))
                .await
                .unwrap(),
            (0, None)
        );
    }
    let screened = node.source.lock().unwrap().requests.len();
    assert_eq!(screened, queries + 2, "only the two declarations logged in full are screened");
}

#[tokio::test]
async fn a_declaration_in_flight_holds_its_slot_and_leaves_orders_theirs() {
    let (logs, _guard) = Logs::capture();
    let node = Node::start("access-declaration-slots", true).await;
    let (trader, first, second) = (key(1), key(2), key(3));
    let later = eip712::address(second.verifying_key());
    node.onboard(&trader).await;
    // The source holds the first wallet's screening, so its declaration stays in flight.
    let gate = Arc::new(Semaphore::new(0));
    node.source.lock().unwrap().hold = Some((vec![eip712::address(first.verifying_key())], gate.clone()));
    let queries = node.source.lock().unwrap().requests.len();
    let in_flight = node.post("/v1/eligibility", declaration(&first, 0));
    tokio::pin!(in_flight);
    tokio::select! {
        answer = &mut in_flight => panic!("answered while the source holds it: {answer:?}"),
        () = async {
            while node.source.lock().unwrap().requests.len() == queries {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        } => {}
    }
    let entries = settled_entries(&node).await;

    // Half of two slots: the next declaration finds no slot it may take. It reaches the log with no call to the
    // source, and the engine rejects its failed screening, using its nonce. The operator hears of it.
    let (status, events, _) = send(&node, 1, Method::POST, "/v1/eligibility", declaration(&second, 0)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (&events[0]["type"], &events[0]["reason"]["reason"]),
        (&json!("eligibility_rejected"), &json!("screening_capacity"))
    );
    assert_eq!(settled_entries(&node).await, entries + 1);
    assert_eq!(node.source.lock().unwrap().requests.len(), queries + 1);
    assert_eq!(node.state.query(move |engine| engine.next_request_nonce(later)).await.unwrap(), 1);
    assert_eq!(logs.count("alert=\"api_declaration_slots_full\""), 1);

    // An order screens through the slot declarations cannot hold: with no fresh decision kept, it calls
    // the source.
    node.forget_decisions();
    let (status, events) = node.post("/v1/orders", order(&trader, 1)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(events.as_array().unwrap().iter().any(|event| event["type"] == "fill"), "{events}");
    assert_eq!(node.source.lock().unwrap().requests.len(), queries + 2, "the order called the source");

    // The held declaration finishes, which frees its slot for the next.
    gate.add_permits(1);
    let (status, events) = in_flight.await;
    assert_eq!((status, &events[0]["type"]), (StatusCode::OK, &json!("eligibility_attested")), "{events}");
    let (status, events) = node.post("/v1/eligibility", declaration(&second, 1)).await;
    assert_eq!((status, &events[0]["type"]), (StatusCode::OK, &json!("eligibility_attested")), "{events}");
}

#[tokio::test]
async fn an_order_that_finds_no_screening_slot_is_refused_in_the_log_with_no_call_to_the_source() {
    let node = Node::start("access-capacity", true).await;
    let client = key(1);
    let account = eip712::address(client.verifying_key());
    node.onboard(&client).await;
    // With no fresh decision kept, the order needs a call to the source, and so a slot.
    node.forget_decisions();
    let occupied = node.state.access.as_ref().unwrap().api_slots.fill();
    let (entries, queries) = (settled_entries(&node).await, node.source.lock().unwrap().requests.len());
    let (status, events) = node.post("/v1/orders", order(&client, 1)).await;
    assert_eq!((status, &events[0]["reason"]["reason"]), (StatusCode::OK, &json!("screening_capacity")), "{events}");
    assert_eq!(settled_entries(&node).await, entries + 1);
    assert_eq!(node.source.lock().unwrap().requests.len(), queries);
    assert_eq!(node.state.query(move |engine| engine.next_request_nonce(account)).await.unwrap(), 2);
    drop(occupied);
    let (status, events) = node.post("/v1/orders", order(&client, 2)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(events.as_array().unwrap().iter().any(|event| event["type"] == "fill"));
    assert_eq!(node.state.query(move |engine| engine.next_request_nonce(account)).await.unwrap(), 3);
    // The decision that order fetched backs the next one, which takes no slot however many are held.
    let occupied = node.state.access.as_ref().unwrap().api_slots.fill();
    let (status, events) = node.post("/v1/orders", order(&client, 3)).await;
    assert_eq!(status, StatusCode::OK, "{events}");
    assert!(events.as_array().unwrap().iter().any(|event| event["type"] == "fill"));
    assert_eq!(node.source.lock().unwrap().requests.len(), queries + 1);
    drop(occupied);
}

#[tokio::test]
async fn an_expired_signed_order_reaches_the_log_and_uses_its_nonce() {
    let node = Node::start("access-expired", true).await;
    let client = key(1);
    let account = eip712::address(client.verifying_key());
    node.onboard(&client).await;
    let mut request: OrderRequest = serde_json::from_value(order(&client, 1)).unwrap();
    let hash = eip712::order_hash(&eip712::domain(31_337, VAULT), &request, 1, NOW - 1);
    request.auth =
        Some(RequestAuth { nonce: 1, expires_at: NOW - 1, signature: eip712::sign(&client, &hash), pq: None });
    let (entries, queries) = (settled_entries(&node).await, node.source.lock().unwrap().requests.len());
    let (status, events) = node.post("/v1/orders", json!(request)).await;
    assert_eq!((status, &events[0]["reason"]["kind"]), (StatusCode::OK, &json!("expired")), "{events}");
    assert_eq!(settled_entries(&node).await, entries + 1);
    // The account's decision is stored from its onboarding, so the order calls no source.
    assert_eq!(node.source.lock().unwrap().requests.len(), queries);
    assert_eq!(node.state.query(move |engine| engine.next_request_nonce(account)).await.unwrap(), 2);
}
/// The number of logged commands once the writer has flushed everything the sequencer applied:
/// the log flushes behind the replies (and checkpoints flush behind commands), so wait until the
/// logged commands reach the applied seq, and count commands only.
pub(super) async fn settled_entries(node: &Node) -> usize {
    let applied =
        node.state.query(|engine| engine.last_seq().map_or(0, |seq| seq + 1)).await.expect("the engine answers")
            as usize;
    loop {
        let logged = node.entries().iter().filter(|entry| matches!(entry, LogEntry::Command(_))).count();
        if logged >= applied {
            return logged;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}
