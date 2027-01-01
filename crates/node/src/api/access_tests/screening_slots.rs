//! The API's screening slots under load: one wallet's requests hold at most its share of them, a
//! client's at most its own, a copy of a signed request holds none, new orders leave closes and withdrawals the
//! reserve, and a request that finds no slot reaches the log with a failed screening, which the engine rejects, while
//! the operator hears of it. A position's stop loss takes the reserve, like a close, and the refusal raises
//! `api_screening_slots_full`.

use std::future::Future;
use std::num::NonZeroU32;
use std::pin::Pin;

use axum::http::Method;
use futures_util::future::join_all;

use super::batch::close_all;
use super::levels::{levels, levels_body, of_type};
use super::pre_deposit::{address, next_nonce, screened};
use super::pre_deposit_budgets::send;
use super::session_keys::registration;
use super::*;
use crate::trusted_time::tests::logs::Logs;

/// The screening shares and reserve of `ops/runbooks/production-node.toml`, in eight slots a test fills.
const PRODUCTION_SLOTS: &str =
    "max_in_flight=8\nmax_in_flight_per_account=2\nmax_in_flight_per_client=4\nreserved_in_flight=2";

/// A tier-0 wallet and its session key send the eight different requests their two buckets admit at
/// once, from one client. Only the wallet's share reaches the source, and while it is there every
/// other wallet still closes, withdraws and declares.
#[tokio::test(flavor = "multi_thread")]
async fn one_wallets_burst_holds_only_its_share_of_the_screening_slots() {
    let node = production_like("screening-slot-share").await;
    let (wallet, session, victim, newcomer) = (key(0x91), key(0x92), key(0x93), key(0x94));
    node.onboard(&wallet).await;
    node.onboard(&victim).await;
    let (status, events) = node.post("/v1/orders", order(&victim, 1)).await;
    assert_eq!(status, StatusCode::OK, "{events}");
    let (status, events) = node.post("/v1/session-keys", registration(&wallet, &session, 1, NOW + 3_600_000)).await;
    assert_eq!(status, StatusCode::OK, "{events}");
    // Two seconds refill both of the wallet's buckets: four requests each at tier 0's 2 a second.
    tokio::time::sleep(Duration::from_millis(2_200)).await;
    // With no fresh decision kept, each request needs a call to the source, and so a slot.
    node.forget_decisions();

    let gate = hold(&node, &[&wallet]);
    let asked = screened(&node);
    let own = (1..=4).map(|id| node.post("/v1/orders", signed_order(&wallet, &wallet, 2, id, false)));
    let keys = (1..=4).map(|id| node.post("/v1/orders", signed_order(&wallet, &session, 0, id, false)));
    let mut burst = Box::pin(join_all(own.chain(keys).collect::<Vec<_>>()));
    assert!(until_in_flight(&node, &mut burst, asked + 1).await.is_none(), "the source holds the wallet's share");
    assert_eq!(screened(&node) - asked, 2, "the wallet's share of the slots");

    let (nonce, before) = (next_nonce(&node, address(&victim)).await, screened(&node));
    let close = node.post("/v1/positions/close-all", close_all(&victim, &victim, nonce, &[1], 100_000)).await;
    node.forget_decisions();
    let nonce = next_nonce(&node, address(&victim)).await;
    let withdraw = node.post("/v1/withdrawals", withdrawal(&victim, nonce)).await;
    let declare = node.post("/v1/eligibility", declaration(&newcomer, 0)).await;
    assert_eq!(
        [close.0, withdraw.0, declare.0],
        [StatusCode::OK; 3],
        "another wallet's close-all, withdrawal and declaration: {close:?} {withdraw:?} {declare:?}"
    );
    assert_eq!(screened(&node) - before, 3, "each of them called the source and took a slot");

    // Past the wallet's share, the burst's requests reach the log with a failed screening. In each nonce sequence, the
    // first request that the engine takes has a failed screening, and the engine rejects it for that screening. The
    // rejection uses the nonce, so the engine rejects every other request of the sequence for its nonce. That includes
    // the two requests that the source held. Under load, the API may admit a request of the burst only after the log
    // shows that its nonce is used. In protocol version `V126` and later, the API rejects such a request before the log
    // (`admit_logged`). The API never rejects a held request that way, because it admitted the two held requests before
    // it screened them.
    gate.add_permits(8);
    let answers = burst.await;
    // The burst's first four orders are the wallet's own, signed with nonce 2. Its last four are signed by the session
    // key with nonce 0. A rejection before the log gives the next nonce of the order's own sequence.
    let used_nonce =
        |i: usize| (StatusCode::CONFLICT, json!({"error": "invalid nonce", "expected": if i < 4 { 3 } else { 1 }}));
    let unlogged = answers.iter().enumerate().filter(|(i, answer)| **answer == used_nonce(*i)).count();
    let logged: Vec<&Value> = answers
        .iter()
        .filter(|(status, _)| *status == StatusCode::OK)
        .map(|(_, events)| &events[0]["reason"])
        .collect();
    assert_eq!(logged.len() + unlogged, answers.len(), "{answers:?}");
    let capacity = logged.iter().filter(|reason| reason["reason"] == "screening_capacity").count();
    let stale = logged.iter().filter(|reason| reason["kind"] == "invalid_nonce").count();
    assert_eq!((capacity, stale + unlogged), (2, 6), "{answers:?}");
    assert!(stale >= 2, "the held requests reach the log: {answers:?}");
}

/// Three wallets' new orders from two clients hold every slot outside the reserve: the first client
/// holds its share of four for two wallets, so the third wallet's is refused there and it sends from
/// another. Then a new order is told to retry, while a stop loss, a close and a withdrawal take the
/// reserve.
#[tokio::test]
async fn new_orders_leave_stop_losses_closes_and_withdrawals_the_reserved_slots() {
    let (logs, _guard) = Logs::capture();
    let mut node = Node::start("screening-slot-reserve", true).await;
    production_slots(&mut node);
    let (first, second, third, trader) = (key(0x91), key(0x92), key(0x93), key(0x94));
    for wallet in [&first, &second, &third, &trader] {
        node.onboard(wallet).await;
    }
    let (status, events) = node.post("/v1/orders", order(&trader, 1)).await;
    assert_eq!(status, StatusCode::OK, "{events}");

    let gate = hold(&node, &[&first, &second, &third]);
    let asked = screened(&node);
    let opening = |client, wallet, nonce, id| {
        send(&node, client, Method::POST, "/v1/orders", signed_order(wallet, wallet, nonce, id, false))
    };
    let mut held = Box::pin(join_all([
        opening(1, &first, 1, 1),
        opening(1, &first, 1, 2),
        opening(1, &second, 1, 1),
        opening(1, &second, 1, 2),
    ]));
    assert!(until_in_flight(&node, &mut held, asked + 4).await.is_none());
    // The first client holds its share, so the third wallet's order from it is rejected in the log for its
    // screening, using its nonce, and the wallet sends from another client.
    let (status, events, _) = opening(1, &third, 1, 1).await;
    assert_eq!((status, &events[0]["reason"]["reason"]), (StatusCode::OK, &json!("screening_capacity")), "{events}");
    let mut more = Box::pin(join_all([opening(2, &third, 2, 1), opening(2, &third, 2, 2)]));
    assert!(until_in_flight(&node, &mut more, asked + 6).await.is_none());

    let (status, events, _) = send(&node, 3, Method::POST, "/v1/orders", order(&trader, 2)).await;
    assert_eq!((status, &events[0]["reason"]["reason"]), (StatusCode::OK, &json!("screening_capacity")), "{events}");
    let stop = levels_body(&trader, &trader, 3, NOW + 60_000, 1, levels(None, Some("99000")));
    let (status, events, _) = send(&node, 3, Method::POST, "/v1/positions/levels", stop).await;
    let set = of_type(&events, "position_levels_set").len();
    assert_eq!((status, set), (StatusCode::OK, 1), "the stop loss takes a reserved slot: {events}");
    // Each of the trader's requests finds no fresh decision kept, so calls the source and takes a slot.
    node.forget_decisions();
    let before = screened(&node);
    let (status, events, _) =
        send(&node, 3, Method::POST, "/v1/orders", signed_order(&trader, &trader, 4, 2, true)).await;
    assert!(status == StatusCode::OK && fills(&events), "the close takes a reserved slot: {events}");
    node.forget_decisions();
    let (status, events, _) = send(&node, 3, Method::POST, "/v1/withdrawals", withdrawal(&trader, 5)).await;
    assert_eq!(screened(&node) - before, 2, "the close and the withdrawal each called the source");
    assert_eq!((status, &events[0]["type"]), (StatusCode::OK, &json!("withdrawal_queued")), "{events}");
    assert_eq!(logs.warnings("api_screening_slots_full"), 1, "the operator hears of the refused order");

    gate.add_permits(6);
    let held = held.await.into_iter().chain(more.await).map(|(status, ..)| status).collect::<Vec<_>>();
    assert_eq!(held, [StatusCode::OK; 6]);
}

/// A credited wallet has declared, so the engine rejects its declaration in the log, using its nonce. Two copies of
/// one signed order take one slot, so another wallet's order screens beside them with the harness's two slots.
#[tokio::test]
async fn a_repeat_declaration_is_refused_in_the_log_and_a_copy_of_a_signed_order_holds_no_screening_slot() {
    let node = Node::start("screening-slot-copies", true).await;
    let (wallet, trader, newcomer) = (key(0x91), key(0x93), key(0x94));
    node.onboard(&wallet).await;
    node.onboard(&trader).await;

    let (status, events) = node.post("/v1/eligibility", declaration(&wallet, 1)).await;
    assert_eq!((status, &events[0]["reason"]["reason"]), (StatusCode::OK, &json!("already_attested")), "{events}");
    assert_eq!(next_nonce(&node, address(&wallet)).await, 2, "the repeat declaration uses its nonce");
    let (status, events) = node.post("/v1/eligibility", declaration(&newcomer, 0)).await;
    assert_eq!(status, StatusCode::OK, "{events}");
    // With no fresh decision kept, each order needs a call to the source, and so a slot.
    node.forget_decisions();

    let gate = hold(&node, &[&wallet]);
    let asked = screened(&node);
    let mut copies = Box::pin(join_all((0..2).map(|_| node.post("/v1/orders", order(&wallet, 2)))));
    assert!(until_in_flight(&node, &mut copies, asked + 1).await.is_none());
    assert_eq!(screened(&node) - asked, 1, "the copies are screened once");
    let nonce = next_nonce(&node, address(&trader)).await;
    let (status, events) = node.post("/v1/orders", order(&trader, nonce)).await;
    assert_eq!(status, StatusCode::OK, "another wallet's order beside the copies: {events}");

    gate.add_permits(1);
    let answers = copies.await;
    assert!(answers.iter().any(|(status, events)| *status == StatusCode::OK && fills(events)), "{answers:?}");
    let copy = (StatusCode::CONFLICT, json!({"error": "the same request is already being screened"}));
    assert!(answers.contains(&copy), "the copy is answered at once: {answers:?}");
}

/// An order that finds every slot held is rejected in the log for its screening, using its nonce, and the operator
/// hears of it once while it lasts.
#[tokio::test]
async fn an_order_that_finds_every_screening_slot_held_is_refused_in_the_log_and_raises_an_alert() {
    let (logs, _guard) = Logs::capture();
    let node = Node::start("screening-slots-full", true).await;
    let trader = key(0x93);
    node.onboard(&trader).await;
    // With no fresh decision kept, each order needs a call to the source, and so a slot.
    node.forget_decisions();
    let occupied = node.state.access.as_ref().unwrap().api_slots.fill();
    for nonce in 1..=2 {
        let (status, events, _) = send(&node, 1, Method::POST, "/v1/orders", order(&trader, nonce)).await;
        let reason = &events[0]["reason"]["reason"];
        assert_eq!((status, reason), (StatusCode::OK, &json!("screening_capacity")), "{events}");
    }
    assert_eq!(logs.warnings("api_screening_slots_full"), 1, "raised once while orders are refused");
    drop(occupied);
    let (status, events, _) = send(&node, 1, Method::POST, "/v1/orders", order(&trader, 3)).await;
    assert!(status == StatusCode::OK && fills(&events), "a freed slot screens the order: {events}");
}

// ── Helpers ──

/// A node with the production genesis's request rates by tier (2, 5, 10 and 20 a second), the
/// production template's `api.request_bursts` (2 seconds of the rate for the account and 2 for its
/// session keys), buckets that refill in real time as production's do, and production's screening
/// shares and reserve in eight slots.
async fn production_like(name: &str) -> Node {
    let mut genesis = dev_config().genesis;
    let tiers = [(0, 25, 2), (100_000, 50, 5), (400_000, 100, 10), (10_000_000, 250, 20)];
    for (tier, (threshold, orders, rate)) in genesis.params.volume_tiers.iter_mut().zip(tiers) {
        (tier.threshold, tier.day_divisor) = (Fixed::from_int(threshold), 1);
        (tier.max_resting_orders, tier.requests_per_second) = (orders, rate);
    }
    let mut api = dev_config().api;
    api.request_bursts.account = NonZeroU32::new(2).unwrap();
    api.request_bursts.session_key = NonZeroU32::new(2).unwrap();
    let mut node = Node::start_from(name, true, true, false, &genesis, ProtocolVersion::LATEST).await;
    node.state.limits = Arc::new(ApiLimits::new(&api));
    production_slots(&mut node);
    node
}

/// Gives `node` production's screening shares and reserve in eight slots, against the same source, with
/// a timeout long enough that a screening the source holds stays in flight however slow the machine.
pub(super) fn production_slots(node: &mut Node) {
    let address = node.source.lock().unwrap().address;
    let config: AccessSection = toml::from_str(&format!(
        "source='{}'\nendpoint='http://{address}'\ntimeout='60s'\nmax_age='1s'\nmax_response_bytes=4096\n{PRODUCTION_SLOTS}",
        eip712::address(key(0x77).verifying_key()),
    ))
    .unwrap();
    node.state.access = Some(Arc::new(AccessClient::new(&config).unwrap()));
    node.app = router(node.state.clone()).layer(Extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 9)))));
}

/// Holds the source's answers about `wallets` until the returned gate gives permits.
pub(super) fn hold(node: &Node, wallets: &[&SigningKey]) -> Arc<Semaphore> {
    let gate = Arc::new(Semaphore::new(0));
    node.source.lock().unwrap().hold = Some((wallets.iter().map(|wallet| address(wallet)).collect(), gate.clone()));
    gate
}

/// A BTC market order of 0.01 for `account`, signed by `signer` with `nonce` and told apart by
/// `client_id`: a buy, or with `close` a reduce-only sell.
pub(super) fn signed_order(
    account: &SigningKey,
    signer: &SigningKey,
    nonce: u64,
    client_id: u64,
    close: bool,
) -> Value {
    let mut request: OrderRequest = serde_json::from_value(order(account, nonce)).unwrap();
    (request.client_id, request.reduce_only) = (client_id, close);
    if close {
        request.side = Side::Sell;
    }
    let hash = eip712::order_hash(&eip712::domain(31_337, VAULT), &request, nonce, NOW + 60_000);
    request.auth =
        Some(RequestAuth { nonce, expires_at: NOW + 60_000, signature: eip712::sign(signer, &hash), pq: None });
    json!(request)
}

/// Whether `events` hold a fill.
pub(super) fn fills(events: &Value) -> bool {
    events.as_array().is_some_and(|events| events.iter().any(|event| event["type"] == "fill"))
}

/// Polls `requests` until the source has been asked at least `first` times in all and no further
/// request has reached it for 300 ms, so every one of them the node admitted is waiting on the
/// source. Returns the answers instead if they all come first.
pub(super) async fn until_in_flight<T>(
    node: &Node,
    requests: &mut Pin<Box<impl Future<Output = T>>>,
    first: usize,
) -> Option<T> {
    tokio::select! {
        answers = requests => Some(answers),
        () = async {
            while screened(node) < first {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let mut asked = screened(node);
            loop {
                tokio::time::sleep(Duration::from_millis(300)).await;
                if screened(node) == asked {
                    break;
                }
                asked = screened(node);
            }
        } => None,
    }
}
