//! Multi-leg orders from `V101`: one signed request fills two to ten market orders in distinct markets, or none,
//! as one sequenced command on one nonce, through `Engine::apply`. A refused order leaves the account, the
//! markets and the house as a command that spent only its nonce would (`rollback`), from `V117` the binary markets
//! a leg's debt would sell bets back in included (`binaries`, `debts`, `launch_values`); its margin is the account's
//! once, on what every leg leaves it (`margin`); its legs' shape, reduce-only closes and the preview are here.

mod common;
#[allow(dead_code)]
#[path = "deposit_reorganisation/support.rs"]
mod reorg;
#[allow(dead_code)]
#[path = "staking/support.rs"]
mod support;

use common::batch::{legs, multi_order, replayed};
use common::close_spread::trade;
use common::events::{fills, only_fill};
use common::portfolio::{genesis_with_grid, pairs};
use common::weekend::client;
use common::{AAPL, BTC, Client, ETH, Harness, UNLISTED, f};
use engine_core::Engine;
use engine_core::command::MultiLeg;
use engine_core::event::{Event, Reject};
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{AccountId, Side};

const V100: ProtocolVersion = ProtocolVersion::V100;
const V101: ProtocolVersion = ProtocolVersion::V101;

/// A `version` log under the BTC and ETH offset group: client 1 holding `amount`, BTC at 100,000 and ETH at 4,000.
pub(crate) fn book(version: ProtocolVersion, amount: &str) -> (Harness, Client) {
    let mut h = genesis_with_grid(version, pairs(100), 750, 0);
    let a = client(&mut h, 1, amount);
    h.price(BTC, "100000");
    h.price(ETH, "4000");
    (h, a)
}

/// `a`'s multi-leg order of `specs` on its next nonce.
pub(crate) fn send(
    h: &mut Harness,
    a: &Client,
    specs: Vec<MultiLeg>,
    reduce_only: bool,
    bound: Option<i64>,
) -> Vec<Event> {
    let nonce = h.engine.next_request_nonce(a.account);
    let cmd = multi_order(h, a, a.account, nonce, specs, reduce_only, bound);
    h.cmd(cmd)
}

/// The leg and reason of the one rejection `events` are.
pub(crate) fn rejected(events: &[Event]) -> (Option<u32>, &Reject) {
    match events {
        [Event::MultiOrderRejected { leg, reason, .. }] => (*leg, reason),
        other => panic!("expected one multi-leg rejection, got {other:?}"),
    }
}

fn nonce(h: &Harness, account: AccountId) -> u64 {
    h.engine.next_request_nonce(account)
}

/// BTC long and ETH short, $400k each, opened with `V101`'s own orders.
pub(crate) const PAIR: [(u32, Side, &str, &str); 2] =
    [(BTC, Side::Buy, "4", "100000"), (ETH, Side::Sell, "100", "4000")];

#[test]
fn before_v101_the_order_is_refused_and_spends_no_nonce() {
    let (mut h, a) = book(V100, "100000");
    let before = nonce(&h, a.account);
    let events = send(&mut h, &a, legs(&PAIR), false, None);
    assert_eq!(rejected(&events), (None, &Reject::BatchUnsupported));
    assert_eq!(nonce(&h, a.account), before);
    assert!(h.engine.accounts()[&a.account].positions.is_empty());
}

#[test]
fn every_leg_fills_in_one_command_on_one_nonce() {
    let (mut h, a) = book(V101, "100000");
    let (before, seq) = (nonce(&h, a.account), h.log.len() as u64);
    let events = send(&mut h, &a, legs(&PAIR), false, None);
    let Some(Event::MultiOrderAccepted { account, group, legs: accepted }) = events.first() else {
        panic!("the order is accepted first: {events:?}")
    };
    assert_eq!((*account, *group), (a.account, seq), "the group is the command's seq");
    let done = fills(&events);
    assert_eq!(done.len(), 2, "{events:?}");
    assert_eq!(accepted, &[(0, done[0].order_id), (1, done[1].order_id)]);
    assert_eq!((done[0].market, done[0].side, done[1].market, done[1].side), (BTC, Side::Buy, ETH, Side::Sell));
    assert_eq!(nonce(&h, a.account), before + 1, "two fills, one nonce");
    let positions = &h.engine.accounts()[&a.account].positions;
    assert_eq!((positions[&BTC].qty, positions[&ETH].qty), (f("4"), f("-100")));
    assert_eq!(replayed(&h).state_root(), h.engine.state_root(), "the log replays to the same root");
}

#[test]
fn each_leg_fills_as_the_order_of_its_own_a_single_order_would() {
    let (mut h, a) = book(V101, "100000");
    let (mut singles, b) = book(V101, "100000");
    let multi = send(&mut h, &a, legs(&PAIR), false, None);
    let solo = [
        only_fill(&trade(&mut singles, &b, BTC, Side::Buy, "4", "100000")).clone(),
        only_fill(&trade(&mut singles, &b, ETH, Side::Sell, "100", "4000")).clone(),
    ];
    let together: Vec<_> = fills(&multi).into_iter().cloned().collect();
    assert_eq!(together, solo, "spreads, prices, fees and order ids are each order's own");
    assert_eq!(h.engine.accounts()[&a.account], singles.engine.accounts()[&b.account]);
    assert_eq!(h.engine.house_nav(), singles.engine.house_nav());
}

#[test]
fn the_shape_of_an_order_is_checked_before_any_leg_fills() {
    let (mut h, a) = book(V101, "100000");
    let before = nonce(&h, a.account);
    let one = legs(&[PAIR[0]]);
    let eleven = legs(&[(BTC, Side::Buy, "0.01", "100000"); 11]);
    let twice = legs(&[PAIR[0], PAIR[1], (BTC, Side::Sell, "1", "100000")]);
    for (specs, why) in [(one, "a single leg"), (eleven, "eleven legs"), (twice, "a market named twice")] {
        let events = send(&mut h, &a, specs, false, None);
        let (leg, reason) = rejected(&events);
        assert!(leg.is_none() && matches!(reason, Reject::InvalidOrder { .. }), "{why}: {events:?}");
    }
    assert_eq!(nonce(&h, a.account), before + 3, "a shape refusal spends its nonce");
    assert!(h.engine.accounts()[&a.account].positions.is_empty());
}

/// `count` legs of 0.01 in distinct markets: the book's BTC, ETH and AAPL, then unlisted ids.
fn distinct_legs(count: u32) -> Vec<MultiLeg> {
    let markets = [BTC, ETH, AAPL].into_iter().chain(91..);
    markets.take(count as usize).map(|market| legs(&[(market, Side::Buy, "0.01", "100")])[0]).collect()
}

#[test]
fn the_leg_count_bounds_refuse_the_whole_order() {
    let (mut h, a) = book(V101, "100000");
    // Eleven distinct markets: refused for their count alone, naming no leg.
    let events = send(&mut h, &a, distinct_legs(11), false, None);
    let (leg, reason) = rejected(&events);
    assert!(leg.is_none(), "{events:?}");
    assert!(matches!(reason, Reject::InvalidOrder { reason } if reason == "a multi-leg order has two to ten legs"));
    // Ten distinct markets pass the shape check and meet their first unlisted market as a leg of their own.
    let events = send(&mut h, &a, distinct_legs(10), false, None);
    assert_eq!(rejected(&events), (Some(3), &Reject::UnknownMarket), "{events:?}");
    // A repeated market is the other shape refusal, with its own reason.
    let twice = legs(&[PAIR[0], PAIR[1], (BTC, Side::Sell, "1", "100000")]);
    let events = send(&mut h, &a, twice, false, None);
    assert!(matches!(rejected(&events), (None, Reject::InvalidOrder { reason }) if reason == "market named twice"));
}

#[test]
fn a_leg_that_is_not_an_order_is_named_by_its_list_index() {
    let (mut h, a) = book(V101, "100000");
    let unlisted = legs(&[PAIR[0], (UNLISTED, Side::Buy, "1", "1")]);
    assert_eq!(rejected(&send(&mut h, &a, unlisted, false, None)), (Some(1), &Reject::UnknownMarket));
    let mut out_of_range = legs(&PAIR);
    out_of_range[0].qty = f("0");
    let events = send(&mut h, &a, out_of_range, false, None);
    assert!(matches!(rejected(&events), (Some(0), Reject::InvalidOrder { .. })), "{events:?}");
    let mut unpriced = legs(&PAIR);
    unpriced[1].quoted = f("-1");
    let events = send(&mut h, &a, unpriced, false, None);
    assert!(matches!(rejected(&events), (Some(1), Reject::InvalidOrder { .. })), "{events:?}");
}

#[test]
fn a_replayed_or_forged_order_is_refused_whole() {
    let (mut h, a) = book(V101, "100000");
    let other = client(&mut h, 2, "100000");
    let n = nonce(&h, a.account);
    let cmd = multi_order(&h, &a, a.account, n, legs(&PAIR), false, None);
    assert_eq!(fills(&h.cmd(cmd.clone())).len(), 2);
    let events = h.cmd(cmd);
    assert_eq!(rejected(&events), (None, &Reject::InvalidNonce { expected: n + 1 }));
    let forged = multi_order(&h, &a, other.account, nonce(&h, a.account), legs(&PAIR), false, None);
    assert_eq!(rejected(&h.cmd(forged)), (None, &Reject::InvalidSignature));
    assert!(h.engine.accounts()[&other.account].positions.is_empty());
}

#[test]
fn a_closed_market_refuses_the_order_at_its_leg() {
    let (mut h, a) = book(V101, "100000");
    // The book opens at 10:00 in New York on a Tuesday; the exchange has closed seven hours on.
    h.advance(7 * 3_600_000);
    h.price(BTC, "100000");
    h.price(ETH, "4000");
    h.price(AAPL, "200");
    let before = h.engine.accounts()[&a.account].clone();
    let events = send(&mut h, &a, legs(&[PAIR[0], (AAPL, Side::Buy, "1", "200")]), false, None);
    assert_eq!(rejected(&events), (Some(1), &Reject::MarketClosed));
    assert_eq!(h.engine.accounts()[&a.account], before);
}

#[test]
fn reduce_only_closes_both_legs_capped_at_the_positions_held() {
    let (mut h, a) = book(V101, "100000");
    assert_eq!(fills(&send(&mut h, &a, legs(&PAIR), false, None)).len(), 2);
    // Sized past each position: each leg closes what is held and no more.
    let closing = legs(&[(BTC, Side::Sell, "9", "100000"), (ETH, Side::Buy, "900", "4000")]);
    let events = send(&mut h, &a, closing, true, None);
    let done = fills(&events);
    assert_eq!(done.iter().map(|fill| fill.qty).collect::<Vec<_>>(), [f("4"), f("100")], "{events:?}");
    assert!(h.engine.accounts()[&a.account].positions.is_empty());
    // With nothing held, a reduce-only leg is refused as one, and names its index.
    let events = send(&mut h, &a, legs(&PAIR), true, None);
    assert_eq!(rejected(&events), (Some(0), &Reject::ReduceOnly));
}

#[test]
fn a_session_key_signs_the_order_for_its_account() {
    let (mut h, a) = book(V101, "100000");
    let key = Client { expires_at: h.ts + 60_000, ..Client::new(9) };
    let session = h.ts + 3_600_000;
    let register = common::session_keys::register(&h, &a, &key, session);
    assert!(matches!(h.cmd(register)[..], [Event::SessionKeyRegistered { .. }]));
    let cmd = multi_order(&h, &key, a.account, nonce(&h, key.account), legs(&PAIR), false, None);
    assert_eq!(fills(&h.cmd(cmd)).len(), 2);
}

#[path = "multi_orders/binaries.rs"]
mod binaries;
#[path = "multi_orders/continuations.rs"]
mod continuations;
#[path = "multi_orders/debts.rs"]
mod debts;
#[path = "multi_orders/equivalence.rs"]
mod equivalence;
#[path = "multi_orders/filled.rs"]
mod filled;
#[path = "multi_orders/interactions.rs"]
mod interactions;
#[path = "multi_orders/launch_values.rs"]
mod launch_values;
#[path = "multi_orders/live.rs"]
mod live;
#[path = "multi_orders/margin.rs"]
mod margin;
#[path = "multi_orders/overlay_debts.rs"]
mod overlay_debts;
#[path = "multi_orders/preview.rs"]
mod preview;
#[path = "multi_orders/rollback.rs"]
mod rollback;
#[path = "multi_orders/write_off.rs"]
mod write_off;
