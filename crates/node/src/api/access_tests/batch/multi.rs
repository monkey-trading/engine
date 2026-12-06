//! `POST /v1/orders/multi` and `GET /v1/accounts/{address}/preview/multi`: one screening request, one log
//! entry and one nonce for a multi-leg order; a refusal names its leg by list index; stale, forged and
//! oversized requests never reach the log; a session key signs the order; and the preview reads the engine
//! copy without moving it.

use engine_core::command::{MultiLeg, MultiOrderRequest};

use crate::api::access_tests::session_keys::registration;
use crate::api::access_tests::spreads::price;
use crate::api::access_tests::*;

mod scenario;

/// A leg in `market` of `qty` quoted at `quoted`.
pub(in crate::api::access_tests) fn leg(market: u32, side: Side, qty: &str, quoted: i64) -> MultiLeg {
    MultiLeg { market, side, qty: qty.parse().unwrap(), quoted: Fixed::from_int(quoted) }
}

/// BTC long against ETH short, at the prices the node holds.
fn pair() -> Vec<MultiLeg> {
    vec![leg(1, Side::Buy, "0.05", 100000), leg(2, Side::Sell, "1", 3000)]
}

/// A signed multi-leg order of `legs` for `account`, signed by `signer` with `nonce`, as a JSON body.
pub(in crate::api::access_tests) fn multi(
    account: &SigningKey,
    signer: &SigningKey,
    nonce: u64,
    legs: Vec<MultiLeg>,
    reduce_only: bool,
) -> Value {
    multi_until(account, signer, nonce, legs, reduce_only, NOW + 60_000)
}

/// `multi`, expiring at `expires_at`.
pub(in crate::api::access_tests) fn multi_until(
    account: &SigningKey,
    signer: &SigningKey,
    nonce: u64,
    legs: Vec<MultiLeg>,
    reduce_only: bool,
    expires_at: i64,
) -> Value {
    let account = eip712::address(account.verifying_key());
    let mut request = MultiOrderRequest { account, legs, reduce_only, max_slippage_bps: None, auth: None };
    let hash = eip712::multi_order_hash(&eip712::domain(31_337, VAULT), &request, nonce, expires_at);
    request.auth = Some(RequestAuth { nonce, expires_at, signature: eip712::sign(signer, &hash), pq: None });
    json!(request)
}

pub(in crate::api::access_tests) fn types(events: &Value) -> Vec<&str> {
    events.as_array().unwrap().iter().map(|event| event["type"].as_str().unwrap()).collect()
}

pub(in crate::api::access_tests) fn logged(node: &Node) -> Vec<u64> {
    node.entries()
        .iter()
        .filter_map(|entry| match entry {
            LogEntry::Command(c) if matches!(c.sequenced.cmd, Command::AccessMultiOrder { .. }) => {
                Some(c.sequenced.seq)
            }
            _ => None,
        })
        .collect()
}

pub(in crate::api::access_tests) async fn next_nonce(node: &Node, account: &SigningKey) -> u64 {
    let id = eip712::address(account.verifying_key());
    node.get(&format!("/v1/accounts/{id}/nonce")).await["next_nonce"].as_u64().unwrap()
}

#[tokio::test]
async fn a_multi_leg_order_is_one_screened_request_one_log_entry_and_one_nonce() {
    let node = Node::start("multi-order", true).await;
    let account = key(1);
    node.onboard(&account).await;
    price(&node, 2, "3000").await;
    node.forget_decisions();
    let screened = node.source.lock().unwrap().requests.len();
    let nonce = next_nonce(&node, &account).await;
    let (status, events) = node.post("/v1/orders/multi", multi(&account, &account, nonce, pair(), false)).await;
    assert_eq!((status, types(&events)), (StatusCode::OK, vec!["multi_order_accepted", "fill", "fill"]), "{events}");
    assert_eq!(node.source.lock().unwrap().requests.len(), screened + 1, "one screening request");
    let seqs = logged(&node);
    assert_eq!(seqs.len(), 1, "one log entry");
    assert_eq!(events[0]["group"], seqs[0], "the group is the command's seq: {events}");
    assert_eq!(events[0]["legs"], json!([[0, events[1]["order_id"]], [1, events[2]["order_id"]]]), "{events}");
    assert_eq!(next_nonce(&node, &account).await, nonce + 1);
}

#[tokio::test]
async fn a_refused_leg_is_named_by_its_index_and_the_order_leaves_the_account_as_it_was() {
    let node = Node::start("multi-order-refused", true).await;
    let account = key(1);
    let id = eip712::address(account.verifying_key());
    node.onboard(&account).await;
    price(&node, 2, "3000").await;
    let nonce = next_nonce(&node, &account).await;
    let slipping = vec![leg(1, Side::Buy, "0.05", 100000), leg(2, Side::Sell, "1", 4000)];
    let (status, events) = node.post("/v1/orders/multi", multi(&account, &account, nonce, slipping, false)).await;
    assert_eq!((status, types(&events)), (StatusCode::OK, vec!["multi_order_rejected"]), "{events}");
    assert_eq!((events[0]["leg"].as_u64(), events[0]["reason"]["kind"].as_str()), (Some(1), Some("slippage")));
    let held = node.state.query(move |engine| engine.accounts()[&id].positions.len()).await.unwrap();
    assert_eq!(held, 0, "the BTC leg before it was undone");
    assert_eq!((logged(&node).len(), next_nonce(&node, &account).await), (1, nonce + 1), "it spent its nonce");

    let (status, events) =
        node.post("/v1/orders/multi", multi(&account, &account, nonce + 1, vec![pair().remove(0)], false)).await;
    assert_eq!((status, types(&events)), (StatusCode::OK, vec!["multi_order_rejected"]), "{events}");
    assert!(events[0]["leg"].is_null(), "an order refused as a whole names no leg: {events}");
    assert_eq!(events[0]["reason"]["kind"], "invalid_order");
}

#[tokio::test]
async fn stale_forged_and_oversized_requests_never_reach_the_log() {
    let node = Node::start("multi-order-admission", true).await;
    let (account, stranger) = (key(1), key(8));
    node.onboard(&account).await;
    price(&node, 2, "3000").await;
    let nonce = next_nonce(&node, &account).await;

    let (status, body) = node.post("/v1/orders/multi", multi(&account, &account, nonce + 5, pair(), false)).await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::CONFLICT, Some("invalid nonce")));
    let (status, body) = node.post("/v1/orders/multi", multi(&account, &stranger, nonce, pair(), false)).await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("invalid signature")));
    let mut altered = multi(&account, &account, nonce, pair(), false);
    altered["legs"][1]["qty"] = json!("100");
    assert_eq!(node.post("/v1/orders/multi", altered).await.0, StatusCode::UNAUTHORIZED);
    // More legs than an order may have is refused before its signature is hashed or a nonce used.
    let many = (0..11).map(|market| leg(market, Side::Buy, "0.05", 1)).collect();
    let (status, body) = node.post("/v1/orders/multi", multi(&account, &account, nonce, many, false)).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::BAD_REQUEST, Some("more legs than a multi-leg order has"))
    );
    assert!(logged(&node).is_empty());
    assert_eq!(next_nonce(&node, &account).await, nonce);
}

#[tokio::test]
async fn a_session_key_signs_a_multi_leg_order_for_its_account() {
    let node = Node::start("multi-order-session-key", true).await;
    let (account, session) = (key(1), key(7));
    node.onboard(&account).await;
    price(&node, 2, "3000").await;
    let register = registration(&account, &session, next_nonce(&node, &account).await, NOW + 3_600_000);
    assert_eq!(node.post("/v1/session-keys", register).await.0, StatusCode::OK);
    let (status, events) = node.post("/v1/orders/multi", multi(&account, &session, 0, pair(), false)).await;
    assert_eq!((status, types(&events)), (StatusCode::OK, vec!["multi_order_accepted", "fill", "fill"]), "{events}");
    let session_id = eip712::address(session.verifying_key());
    assert_eq!(node.get(&format!("/v1/accounts/{session_id}/nonce")).await["next_nonce"], 1);
}

#[tokio::test]
async fn the_preview_prices_the_legs_the_order_fills_and_moves_nothing() {
    let node = Node::start("multi-order-preview", true).await;
    let account = key(1);
    let id = eip712::address(account.verifying_key());
    node.onboard(&account).await;
    price(&node, 2, "3000").await;
    let entries = node.entries().len();
    let preview = node.get(&format!("/v1/accounts/{id}/preview/multi?legs=1:buy:0.05,2:sell:1")).await;
    assert_eq!(preview["account"], json!(id), "{preview}");
    assert!(preview["refused"].is_null(), "{preview}");
    let priced: Vec<_> =
        preview["legs"].as_array().unwrap().iter().map(|leg| leg["market"].as_u64().unwrap()).collect();
    assert_eq!(priced, [1, 2], "{preview}");
    assert_eq!(node.entries().len(), entries, "a preview logs nothing");

    let nonce = next_nonce(&node, &account).await;
    let (_, events) = node.post("/v1/orders/multi", multi(&account, &account, nonce, pair(), false)).await;
    let fill = |index: usize| events[index]["price"].clone();
    assert_eq!(
        [preview["legs"][0]["fill"]["price"].clone(), preview["legs"][1]["fill"]["price"].clone()],
        [fill(1), fill(2)]
    );

    let reducing = node.get(&format!("/v1/accounts/{id}/preview/multi?legs=2:buy:5,1:sell:5&reduce_only=true")).await;
    assert!(reducing["refused"].is_null(), "{reducing}");
    let single = node.get(&format!("/v1/accounts/{id}/preview/multi?legs=1:buy:0.05")).await;
    assert!(single["refused"]["leg"].is_null() && single["refused"]["reason"]["kind"] == "invalid_order", "{single}");
}

#[tokio::test]
async fn a_malformed_preview_is_refused() {
    let node = Node::start("multi-order-preview-bad", true).await;
    let id = eip712::address(key(1).verifying_key());
    for legs in ["1:buy", "1:hold:1", "x:buy:1", "1:buy:1:1", "1:buy:abc"] {
        let response = node
            .app
            .clone()
            .oneshot(Request::get(format!("/v1/accounts/{id}/preview/multi?legs={legs}")).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{legs}");
    }
}

#[tokio::test]
async fn only_a_multi_leg_order_over_held_markets_takes_the_screening_reserve() {
    let node = Node::start("multi-order-reserve", true).await;
    let account = key(1);
    let id = eip712::address(account.verifying_key());
    node.onboard(&account).await;
    price(&node, 2, "3000").await;
    let held = |markets: &'static [u32]| {
        node.state.query(move |engine| crate::api::multi::holds_every_leg(engine, id, markets))
    };
    assert!(!held(&[1, 2]).await.unwrap(), "nothing held");
    let (status, events) = node
        .post("/v1/orders/multi", multi(&account, &account, next_nonce(&node, &account).await, pair(), false))
        .await;
    assert_eq!(status, StatusCode::OK, "{events}");
    assert!(held(&[1, 2]).await.unwrap(), "both legs' markets held");
    assert!(!held(&[1, 40]).await.unwrap(), "one leg's market not held");
    assert!(!held(&[]).await.unwrap(), "an empty list is no order");
    assert!(!held(&[1]).await.unwrap(), "one leg is no order");
}
