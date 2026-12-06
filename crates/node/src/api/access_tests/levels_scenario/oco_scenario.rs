//! One-cancels-other orders, from `V99`, through the API: `POST /v1/orders/oco` rests two orders on one
//! signed, screened request, the account read shows each leg's link, and a fill or cancel of either cancels
//! the other. The dev scenario at the end runs them on a dev node with deterministic time, the history, the
//! public log's replay and a restart, with BTC-USD's index starting at 100,000.

use engine_core::command::{OcoLeg, OcoRequest};
use engine_core::event::CancelReason;
use engine_core::types::MarketId;

use super::super::earned_leverage::wait;
use super::super::levels::{levels, of_type, order};
use super::super::spreads::price;
use super::super::*;
use super::{accepted, fill_of, history, id, levels_node, read, restart, serve_history};
use crate::clock::Clock;

const BTC: MarketId = 1;
/// Past BTC's one-minute move window, so the next price is measured from itself and raises no stress.
const PAST_THE_MOVE_WINDOW_MS: u64 = 70_000;

/// A resting leg of `qty` BTC, with `client_id`.
pub(in crate::api::access_tests) fn leg(
    client_id: u64,
    side: Side,
    qty: &str,
    kind: OrderKind,
    reduce_only: bool,
) -> OcoLeg {
    OcoLeg { client_id, market: BTC, side, qty: qty.parse().unwrap(), kind, reduce_only }
}

/// A stop order at `price`.
fn stop(price: &str) -> OrderKind {
    OrderKind::Stop { price: price.parse().unwrap() }
}

/// A limit order at `price`.
pub(in crate::api::access_tests) fn limit(price: &str) -> OrderKind {
    OrderKind::Limit { price: price.parse().unwrap() }
}

/// The breakout pair: a buy stop at `above` and a sell stop at `below`, 0.1 BTC each.
pub(in crate::api::access_tests) fn breakout(above: &str, below: &str) -> [OcoLeg; 2] {
    [leg(1, Side::Buy, "0.1", stop(above), false), leg(2, Side::Sell, "0.1", stop(below), false)]
}

/// The exit pair of a long: a reduce-only take profit at `above` and stop loss at `below`, `qty` BTC each.
pub(in crate::api::access_tests) fn exits(qty: &str, above: &str, below: &str) -> [OcoLeg; 2] {
    [leg(1, Side::Sell, qty, limit(above), true), leg(2, Side::Sell, qty, stop(below), true)]
}

/// `client`'s pair of `legs`, signed by `signer` with `nonce`, expiring at `expires_at`, as a JSON body.
pub(in crate::api::access_tests) fn oco_body(
    client: &SigningKey,
    signer: &SigningKey,
    nonce: u64,
    expires_at: i64,
    legs: [OcoLeg; 2],
) -> Value {
    let mut request = OcoRequest { account: id(client), legs, auth: None };
    let hash = eip712::oco_hash(&eip712::domain(31_337, VAULT), &request, nonce, expires_at);
    request.auth = Some(RequestAuth { nonce, expires_at, signature: eip712::sign(signer, &hash), pq: None });
    json!(request)
}

/// `client`'s pair of `legs` through the pair route, signed with its next nonce and an expiry a minute from
/// the node's time: its status and events.
async fn rest_pair(node: &Node, client: &SigningKey, legs: [OcoLeg; 2]) -> (StatusCode, Value) {
    let account = id(client);
    let nonce = node.state.query(move |engine| engine.next_request_nonce(account)).await.unwrap();
    node.post("/v1/orders/oco", oco_body(client, client, nonce, node.clock.now_ms() + 60_000, legs)).await
}

/// The ids of the orders `events` accepted.
fn accepted_ids(events: &Value) -> Vec<u64> {
    of_type(events, "order_accepted").iter().map(|event| event["order_id"].as_u64().unwrap()).collect()
}

/// The `(order id, reason)` of each order `events` cancelled.
fn cancelled(events: &Value) -> Vec<(u64, String)> {
    of_type(events, "order_cancelled")
        .iter()
        .map(|event| (event["order_id"].as_u64().unwrap(), event["reason"].as_str().unwrap().to_owned()))
        .collect()
}

/// Whether `events` cancel `order_id` as the other leg of a pair.
fn cancelled_with_its_pair(events: &[Event], order_id: u64) -> bool {
    events.iter().any(|event| {
        matches!(event, Event::OrderCancelled { order_id: id, reason: CancelReason::Linked, .. } if *id == order_id)
    })
}

/// The nonce `who` signs its next request with.
async fn next_nonce(node: &Node, who: &SigningKey) -> u64 {
    node.get(&format!("/v1/accounts/{}/nonce", id(who))).await["next_nonce"].as_u64().unwrap()
}

/// How many pairs `node`'s log holds.
fn pairs_logged(node: &Node) -> usize {
    let is_pair = |cmd: &Command| matches!(cmd, Command::AccessPlaceOco { .. });
    node.entries().iter().filter(|entry| matches!(entry, LogEntry::Command(c) if is_pair(&c.sequenced.cmd))).count()
}

/// How many orders the account read `read` shows resting.
fn resting(read: &Value) -> usize {
    read["orders"].as_object().expect("the read lists orders").len()
}

/// `client`'s cancel of `order_id`, with its next nonce and an expiry a minute from the node's time.
async fn cancel(node: &Node, client: &SigningKey, order_id: u64) -> Value {
    let account = id(client);
    let nonce = node.state.query(move |engine| engine.next_request_nonce(account)).await.unwrap();
    let expires_at = node.clock.now_ms() + 60_000;
    let hash = eip712::cancel_hash(&eip712::domain(31_337, VAULT), account, order_id, nonce, expires_at);
    let auth = RequestAuth { nonce, expires_at, signature: eip712::sign(client, &hash), pq: None };
    let body = json!({ "account": account, "order_id": order_id, "auth": auth });
    accepted(node.post("/v1/orders/cancel", body).await)
}

#[tokio::test]
async fn a_pair_is_one_screened_log_entry_on_one_nonce_and_a_session_key_may_send_it() {
    let node = Node::start("oco-request", true).await;
    let (client, session) = (key(0x76), key(0x77));
    node.onboard(&client).await;
    node.forget_decisions();
    let nonce = next_nonce(&node, &client).await;
    let screened = node.source.lock().unwrap().requests.len();
    let before = pairs_logged(&node);
    let events = accepted(rest_pair(&node, &client, breakout("101000", "99000")).await);
    let ids = accepted_ids(&events);
    assert_eq!(ids.len(), 2, "{events}");
    assert_eq!(node.source.lock().unwrap().requests.len(), screened + 1, "one screening request");
    assert_eq!(pairs_logged(&node), before + 1, "one log entry");
    assert_eq!(next_nonce(&node, &client).await, nonce + 1, "one nonce covers both legs");
    let read = read(&node, &client).await;
    let orders = &read["orders"];
    assert_eq!(
        (&orders[ids[0].to_string()]["link"], &orders[ids[1].to_string()]["link"]),
        (&json!(ids[1]), &json!(ids[0]))
    );

    // A leg altered after signing fails the signature, so the request never reaches the log.
    let before = pairs_logged(&node);
    let mut altered = oco_body(&client, &client, nonce + 1, NOW + 60_000, breakout("101000", "99000"));
    altered["legs"][1]["qty"] = json!("0.2");
    assert_eq!(node.post("/v1/orders/oco", altered).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(pairs_logged(&node), before);

    // A registered session key places a pair for the account on its own nonce sequence.
    let registration = super::super::session_keys::registration(&client, &session, nonce + 1, NOW + 3_600_000);
    assert_eq!(node.post("/v1/session-keys", registration).await.0, StatusCode::OK);
    let body = oco_body(&client, &session, 0, NOW + 60_000, breakout("102000", "98000"));
    let events = accepted(node.post("/v1/orders/oco", body).await);
    assert_eq!(accepted_ids(&events).len(), 2, "{events}");
    assert_eq!(next_nonce(&node, &session).await, 1, "the key's own sequence started at zero");
}

#[tokio::test(flavor = "multi_thread")]
async fn dev_scenario_oco_orders_cancel_each_other_on_a_fill_or_a_cancel() {
    let (mut node, genesis) = levels_node("oco-dev-scenario").await;
    let wallets: [SigningKey; 3] = std::array::from_fn(|n| key(0xb1 + u8::try_from(n).unwrap()));
    for wallet in &wallets {
        node.onboard(wallet).await;
    }
    let [a, b, c] = &wallets;

    // 1. A rests a breakout pair around 100,000, each leg linked to the other.
    price(&node, BTC, "100000").await;
    let events = accepted(rest_pair(&node, a, breakout("101000", "99000")).await);
    let pair = accepted_ids(&events);
    let held = read(&node, a).await;
    assert_eq!(
        (held["orders"][pair[0].to_string()]["link"].clone(), held["orders"][pair[1].to_string()]["link"].clone()),
        (json!(pair[1]), json!(pair[0])),
        "{held}"
    );

    // 2. The index rises to 101,500: the buy stop fills and the sell stop is cancelled with it.
    wait(&node, PAST_THE_MOVE_WINDOW_MS).await;
    let events = price(&node, BTC, "101500").await;
    assert_eq!(fill_of(&events, a).order_id, pair[0], "{events:?}");
    assert!(cancelled_with_its_pair(&events, pair[1]), "{events:?}");
    let held = read(&node, a).await;
    assert_eq!((held["positions"]["1"]["qty"].clone(), resting(&held)), (json!("0.1"), 0), "{held}");

    // 3. A's exits rest beside the long, 103,000 above and 100,500 below; cancelling the stop cancels both.
    let events = accepted(rest_pair(&node, a, exits("0.1", "103000", "100500")).await);
    let exit = accepted_ids(&events);
    let events = cancel(&node, a, exit[1]).await;
    assert_eq!(cancelled(&events), [(exit[1], "client".into()), (exit[0], "linked".into())], "{events}");
    assert_eq!(resting(&read(&node, a).await), 0);

    // 4. The exits rest again; the index reaches 103,500, the take profit fills the whole long, clamped to
    // what is held, and the stop loss is cancelled.
    let events = accepted(rest_pair(&node, a, exits("0.2", "103000", "100500")).await);
    let exit = accepted_ids(&events);
    wait(&node, PAST_THE_MOVE_WINDOW_MS).await;
    let events = price(&node, BTC, "103500").await;
    let fill = fill_of(&events, a);
    assert_eq!((fill.order_id, fill.qty, fill.position), (exit[0], "0.1".parse().unwrap(), Fixed::ZERO), "{events:?}");
    assert!(cancelled_with_its_pair(&events, exit[1]), "{events:?}");
    assert_eq!(resting(&read(&node, a).await), 0);

    // 5. A fresh wallet rests twelve pairs, 24 of its tier's 25 slots: a thirteenth is refused naming the
    // tier, and a single order takes the last slot.
    for n in 0..12 {
        let legs =
            [leg(n, Side::Buy, "0.01", limit("90000"), false), leg(n + 100, Side::Buy, "0.01", limit("89000"), false)];
        assert_eq!(accepted_ids(&accepted(rest_pair(&node, b, legs).await)).len(), 2);
    }
    let legs = [leg(7, Side::Buy, "0.01", limit("90000"), false), leg(8, Side::Buy, "0.01", limit("89000"), false)];
    let events = accepted(rest_pair(&node, b, legs).await);
    let reason = json!({ "kind": "tier_order_limit", "tier": 0, "max": 25 });
    assert_eq!(
        (&events[0]["type"], &events[0]["client_id"], &events[0]["reason"]),
        (&json!("order_rejected"), &json!(8), &reason),
        "{events}"
    );
    assert_eq!(resting(&read(&node, b).await), 24);
    let single = order(&node, b, BTC, Side::Buy, "0.01", limit("88000"), levels(None, None)).await;
    assert_eq!(accepted_ids(&accepted(single)).len(), 1);

    // 6. With the index back at 100,000, C rests a breakout pair, which a restarted node recovers linked: a
    // price through the sell stop after the restart fills it and cancels the buy stop.
    wait(&node, PAST_THE_MOVE_WINDOW_MS).await;
    price(&node, BTC, "100000").await;
    let events = accepted(rest_pair(&node, c, breakout("101500", "99500")).await);
    let pair_c = accepted_ids(&events);
    assert_eq!(pair_c.len(), 2);

    // 7. The history names each cancel's reason; the public log replays to the same accounts, and the
    // restarted node to the same root.
    serve_history(&mut node).await;
    let reasons: Vec<Value> =
        history(&node, a, "order_cancelled").await.iter().map(|event| event["reason"].clone()).collect();
    assert_eq!(reasons, [json!("linked"), json!("linked"), json!("client"), json!("linked")], "newest first");
    let domain = crate::log::CheckpointDomain { chain_id: 31_337, vault: VAULT };
    let signer = AccountId(EnclaveKey::test_key().address());
    let mut replayed = replay_with_signer(&node.entries(), domain, signer).unwrap().engine;
    let accounts: Vec<AccountId> = wallets.iter().map(id).collect();
    let live_accounts = accounts.clone();
    let live = node
        .state
        .query(move |engine| live_accounts.iter().map(|id| engine.accounts()[id].clone()).collect::<Vec<_>>());
    assert_eq!(live.await.unwrap(), accounts.iter().map(|id| replayed.accounts()[id].clone()).collect::<Vec<_>>());
    let root = restart(&mut node, &genesis).await;
    assert_eq!(root, replayed.state_root());
    assert_eq!(resting(&read(&node, c).await), 2);
    wait(&node, PAST_THE_MOVE_WINDOW_MS).await;
    let events = price(&node, BTC, "99400").await;
    assert_eq!(fill_of(&events, c).order_id, pair_c[1], "{events:?}");
    assert!(cancelled_with_its_pair(&events, pair_c[0]), "{events:?}");
    assert_eq!(resting(&read(&node, c).await), 0);
}
