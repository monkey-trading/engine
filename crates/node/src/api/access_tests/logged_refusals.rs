//! Tests the refusals of signed requests in the log, in protocol version `V123` and later. Each compact record contains
//! the digest that the request's signature covers. The engine logs the record's reason, and a replay reaches the same
//! refusal. A copy of a request on a used nonce is rejected with nothing logged. So is a record past the account's
//! refusal allowance.

use engine_core::event::Reject;
use engine_core::request_limits::{REFUSALS_PER_ACCOUNT, RefusedRequest, RequestKind, UNCREDITED_REFUSALS};
use futures_util::FutureExt;

use super::pre_deposit::{address, next_nonce};
use super::session_keys::registration;
use super::*;
use crate::trusted_time::tests::logs::Logs;

#[tokio::test]
async fn each_compact_refusal_names_its_digest_and_reason_and_replays_to_them() {
    let node = Node::start("logged-refusals", true).await;
    let (client, stranger, undeclared, session) = (key(0xa1), key(0xa2), key(0xa3), key(0xa4));
    node.onboard(&client).await;
    let (status, events) = node.post("/v1/orders", order(&client, 1)).await;
    assert_eq!(status, StatusCode::OK, "{events}");

    // A used nonce is rejected with nothing logged, since the log's nonces prove it. A nonce ahead, an order from an
    // account never credited, and a session key's registration before a declaration are each logged as a record.
    let invalid = (StatusCode::CONFLICT, json!({ "error": "invalid nonce", "expected": 2 }));
    let logged = node.commands();
    assert_eq!(node.post("/v1/orders", order(&client, 1)).await, invalid);
    assert_eq!(node.commands(), logged);
    assert_eq!(node.post("/v1/orders", order(&client, 5)).await, invalid);
    let (status, body) = node.post("/v1/orders", order(&stranger, 0)).await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::FORBIDDEN, Some("account has never been credited")));
    let register = registration(&undeclared, &session, 0, NOW + 3_600_000);
    let (status, body) = node.post("/v1/session-keys", register).await;
    let must_declare = Some("a never-credited account must declare first");
    assert_eq!((status, body["error"].as_str()), (StatusCode::FORBIDDEN, must_declare));

    let digest = |key: &SigningKey, nonce| {
        let mut request: OrderRequest = serde_json::from_value(order(key, nonce)).unwrap();
        request.auth = None;
        eip712::order_hash(&eip712::domain(31_337, VAULT), &request, nonce, NOW + 60_000)
    };
    let record = |key: &SigningKey, nonce, kind, digest| {
        let account = address(key);
        RefusedRequest { account, signer: account, nonce, expires_at: NOW + 60_000, kind, digest }
    };
    let registration_digest = eip712::session_key_registration_hash(
        &eip712::domain(31_337, VAULT),
        address(&undeclared),
        address(&session),
        NOW + 3_600_000,
        0,
        NOW + 60_000,
    );
    let stale = Some(Reject::InvalidNonce { expected: 2 });
    let expected = vec![
        (record(&client, 5, RequestKind::Order, digest(&client, 5)), stale),
        (record(&stranger, 0, RequestKind::Order, digest(&stranger, 0)), Some(Reject::NotCredited)),
        (record(&undeclared, 0, RequestKind::RegisterSessionKey, registration_digest), Some(Reject::NotDeclared)),
    ];
    let entries = node.entries();
    assert_eq!(refusals(&entries), expected);
    assert_eq!(next_nonce(&node, address(&client)).await, 2, "no record uses a nonce");

    // A replay of the log applies each record, and checks each against the refusal that the log records.
    let replayed = replay(&entries).expect("the replay reaches every logged refusal").engine;
    assert_eq!(replayed.next_request_nonce(address(&client)), 2);
}

#[tokio::test]
async fn records_past_the_accounts_refusal_allowance_are_refused_with_nothing_logged() {
    let node = Node::start("logged-refusals-allowance", true).await;
    let client = key(0xa5);
    node.onboard(&client).await;
    let (status, events) = node.post("/v1/orders", order(&client, 1)).await;
    assert_eq!(status, StatusCode::OK, "{events}");
    // Records of an order on a nonce ahead of the next spend the account's share of the allowance.
    for _ in 0..REFUSALS_PER_ACCOUNT.burst {
        assert_eq!(node.post("/v1/orders", order(&client, 5)).await.0, StatusCode::CONFLICT);
    }
    let logged = node.commands();
    let (status, body) = node.post("/v1/orders", order(&client, 5)).await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::TOO_MANY_REQUESTS, Some("rate limited")));
    assert_eq!(node.commands(), logged);

    // The sequencer rejects a record past the allowance at its own timestamp, however the record reached it. It
    // answers with no events, and logs nothing.
    let account = address(&client);
    let record = RefusedRequest {
        account,
        signer: account,
        nonce: 5,
        expires_at: NOW + 60_000,
        kind: RequestKind::Order,
        digest: eip712::B256::repeat_byte(5),
    };
    let events = node.state.submit(Command::RefusedRequest(record)).await.expect("the sequencer answers");
    assert!(events.is_empty(), "{events:?}");
    assert_eq!(node.commands(), logged);
}

#[tokio::test]
async fn two_records_that_race_for_the_last_token_log_one_and_answer_the_other_as_rate_limited() {
    let node = Node::start("logged-refusals-race", true).await;
    let client = key(0xa6);
    node.onboard(&client).await;
    for _ in 1..REFUSALS_PER_ACCOUNT.burst {
        assert_eq!(node.post("/v1/orders", order(&client, 5)).await.0, StatusCode::CONFLICT);
    }
    // One token of the account's share is left, and two records arrive at once.
    let logged = node.commands();
    let (first, second) =
        tokio::join!(node.post("/v1/orders", order(&client, 5)), node.post("/v1/orders", order(&client, 6)));
    let mut statuses = [first.0, second.0];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::CONFLICT, StatusCode::TOO_MANY_REQUESTS], "{first:?} {second:?}");
    assert_eq!(node.commands(), logged + 1);
}

#[tokio::test]
async fn a_record_stamped_past_a_due_rollover_answers_with_its_own_refusal_alone() {
    let node = Node::start("logged-refusals-rollover", true).await;
    let client = key(0xa7);
    node.onboard(&client).await;
    // A day passes with no command, so the record's timestamp passes a due rollover.
    const DAY: i64 = 24 * 60 * 60 * 1000;
    node.clock.advance(Duration::from_millis(DAY as u64));
    node.retrust().await;
    let invalid = (StatusCode::CONFLICT, json!({ "error": "invalid nonce", "expected": 1 }));
    assert_eq!(node.post("/v1/orders", order_expiring(&client, 5, NOW + DAY + 60_000)).await, invalid);
    // The sequencer stamps a tick first, so the record's entry holds its own refusal alone.
    let entries = node.entries();
    let commands: Vec<_> = entries
        .iter()
        .filter_map(|entry| match entry {
            LogEntry::Command(command) => Some(command),
            _ => None,
        })
        .collect();
    let [.., tick, record] = commands.as_slice() else { panic!("the log holds the tick and the record") };
    assert!(matches!(tick.sequenced.cmd, Command::Tick), "{:?}", tick.sequenced.cmd);
    let events = record.events.as_deref().unwrap_or_default();
    assert!(matches!(events, [Event::RequestRefused { .. }]), "{events:?}");
}

#[tokio::test]
async fn a_record_turned_away_for_the_shared_part_raises_the_alert_after_the_part_refills() {
    let (logs, _guard) = Logs::capture();
    let node = Node::start("logged-refusals-refill", true).await;
    // One token of the part of the allowance that never-credited accounts share is left.
    for seed in 0x10..0x10 + u8::try_from(UNCREDITED_REFUSALS.burst - 1).unwrap() {
        assert_eq!(node.post("/v1/orders", order(&key(seed), 0)).await.0, StatusCode::FORBIDDEN);
    }
    // Two records race for it. Each route runs only while the test polls it. Both query the engine before either
    // sends its record, so the sequencer logs the first and turns the second away.
    let route = |body: Value| {
        let request = Request::post("/v1/orders")
            .header("content-type", "application/json")
            .header("x-forwarded-for", "203.0.113.99")
            .header("forwarded", "for=203.0.113.99")
            .body(Body::from(body.to_string()))
            .unwrap();
        Box::pin(node.app.clone().oneshot(request))
    };
    let barrier = || node.state.query(|engine| engine.last_seq());
    let (mut first, mut second) = (route(order(&key(0x60), 0)), route(order(&key(0x61), 0)));
    assert!(first.as_mut().now_or_never().is_none() && second.as_mut().now_or_never().is_none());
    barrier().await.unwrap();
    assert!(first.as_mut().now_or_never().is_none() && second.as_mut().now_or_never().is_none());
    barrier().await.unwrap();

    // The part refills before the API reads the answers. The answer to the record turned away still raises the alert.
    node.clock.advance(Duration::from_secs(2));
    node.retrust().await;
    let mut statuses = [first.await.unwrap().status(), second.await.unwrap().status()];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::FORBIDDEN, StatusCode::TOO_MANY_REQUESTS]);
    assert_eq!(logs.count("a compact refusal past the refusal allowance; nothing logged"), 1, "the sequencer's");
    assert_eq!(logs.warnings("api_refusal_allowance_full"), 1);
}

/// Returns each compact refusal that `entries` log, with the reason that the engine logged for it.
fn refusals(entries: &[LogEntry]) -> Vec<(RefusedRequest, Option<Reject>)> {
    let refused = |entry: &LogEntry| {
        let LogEntry::Command(command) = entry else { return None };
        let Command::RefusedRequest(request) = &command.sequenced.cmd else { return None };
        let reason = command.events.iter().flatten().find_map(|event| match event {
            Event::RequestRefused { reason, .. } => Some(reason.clone()),
            _ => None,
        });
        Some((request.clone(), reason.expect("a compact refusal logs its event")))
    };
    entries.iter().filter_map(refused).collect()
}
