//! One-cancels-other pairs from `V99`, through `Engine::apply`: two resting legs in one market on one signed
//! request, both or neither, of which a fill or a cancel of either cancels the other.

mod common;

use common::close_spread::{fund, rest, trade};
use common::events::{only_fill, rejection};
use common::micro::{copy, step_through};
use common::oco::{accepted, assert_paired, cancelled, funded, limit, oco, oco_cmd, reducing, resting, stop};
use common::session_keys::{funded_at, register};
use common::{AAPL, BTC, Client, ETH, Harness, f, ny};
use engine_core::access::{AccessEvidence, AccessReject, SourceFailure};
use engine_core::command::{AdminCommand, Command, OcoLeg, OrderKind};
use engine_core::corporate::{Adjustment, CorporateAction};
use engine_core::event::{CancelReason, Event, Reject};
use engine_core::params::DEFAULT_MAX_RESTING_ORDERS;
use engine_core::protocol::ProtocolVersion;
use engine_core::spread_tier::SpreadTier;
use engine_core::types::Side;
use engine_core::volume_tier::ACTIVATION_MAX_RESTING_ORDERS;

/// The harness's trailing window for fast moves: a price past it leaves BTC at stress level 0.
const MOVE_WINDOW_MS: i64 = 60_000;

/// BTC priced at `mid` once the fast-move window has passed since the last price, so the move to it
/// raises no stress.
fn calm(h: &mut Harness, mid: &str) -> Vec<Event> {
    h.advance(MOVE_WINDOW_MS + 1);
    h.price(BTC, mid)
}

/// The breakout pair at BTC's index of 100000: a buy stop above it and a sell stop below it, 0.1 each.
fn breakout() -> [OcoLeg; 2] {
    [stop(11, BTC, Side::Buy, "0.1", "101000"), stop(12, BTC, Side::Sell, "0.1", "99000")]
}

#[test]
fn a_pair_rests_both_legs_on_one_nonce_each_linked_to_the_other() {
    let (mut h, a, _) = funded();
    let nonce = h.engine.next_request_nonce(a.account);
    let events = oco(&mut h, &a, breakout());
    let ids = accepted(&events);
    assert_eq!(ids.len(), 2, "{events:?}");
    assert_eq!(h.engine.next_request_nonce(a.account), nonce + 1, "one nonce covers both legs");
    let orders = &h.engine.accounts()[&a.account].orders;
    assert_eq!(orders.len(), 2);
    assert_eq!((orders[&ids[0]].link, orders[&ids[1]].link), (Some(ids[1]), Some(ids[0])));
    assert_eq!((orders[&ids[0]].client_id, orders[&ids[1]].client_id), (11, 12));
    assert_paired(&h, &a);
    assert_eq!(orders[&ids[0]].side, Side::Buy);
    assert_eq!(orders[&ids[1]].side, Side::Sell);
}

#[test]
fn a_pair_with_a_refused_leg_rests_neither_and_names_the_leg() {
    let (mut h, a, _) = funded();
    // A quantity of zero on the second leg, and a price past the input bound on the first.
    let invalid = |reason: &str| Reject::InvalidOrder { reason: reason.into() };
    let legs = [stop(11, BTC, Side::Buy, "0.1", "101000"), stop(12, BTC, Side::Sell, "0", "99000")];
    let events = oco(&mut h, &a, legs);
    let refusal = Event::OrderRejected { account: a.account, client_id: 12, reason: invalid("qty out of range") };
    assert_eq!(events, [refusal], "one rejection, naming the leg");
    assert!(resting(&h, &a).is_empty(), "the other leg does not rest alone");
    let legs = [stop(11, BTC, Side::Buy, "0.1", "2000000000"), stop(12, BTC, Side::Sell, "0.1", "99000")];
    let events = oco(&mut h, &a, legs);
    let refusal = Event::OrderRejected { account: a.account, client_id: 11, reason: invalid("price out of range") };
    assert_eq!(events, [refusal]);
    assert!(resting(&h, &a).is_empty());
}

#[test]
fn legs_in_different_markets_or_that_are_not_resting_orders_are_refused() {
    let (mut h, a, _) = funded();
    h.price(ETH, "3000");
    let apart = [stop(11, BTC, Side::Buy, "0.1", "101000"), stop(12, ETH, Side::Sell, "1", "2900")];
    let events = oco(&mut h, &a, apart);
    assert_eq!(rejection(&events), &Reject::InvalidOrder { reason: "the legs of a pair name one market".into() });
    let market = OcoLeg { kind: OrderKind::Market { quoted: f("100000"), max_slippage_bps: None }, ..breakout()[1] };
    let events = oco(&mut h, &a, [breakout()[0], market]);
    assert_eq!(rejection(&events), &Reject::InvalidOrder { reason: "a pair rests limit and stop orders".into() });
    assert!(resting(&h, &a).is_empty());
}

#[test]
fn a_pair_before_v99_is_refused_and_uses_no_nonce() {
    let (mut h, a, _) = funded_at(ProtocolVersion::V96);
    let nonce = h.engine.next_request_nonce(a.account);
    let events = oco(&mut h, &a, breakout());
    assert_eq!(rejection(&events), &Reject::OcoUnsupported);
    assert_eq!(h.engine.next_request_nonce(a.account), nonce);
    assert!(resting(&h, &a).is_empty());
}

#[test]
fn a_pair_signed_by_another_key_or_over_other_legs_is_refused() {
    let (mut h, a, other) = funded();
    let nonce = h.engine.next_request_nonce(a.account);
    let events = h.cmd(oco_cmd(&h, &other, a.account, nonce, breakout()));
    assert_eq!(rejection(&events), &Reject::InvalidSignature);
    // The signature covers every field of both legs: a leg changed after signing is another request.
    let Command::AccessPlaceOco { mut request, evidence } = oco_cmd(&h, &a, a.account, nonce, breakout()) else {
        unreachable!("a pair command");
    };
    request.legs[1].qty = f("0.2");
    let events = h.cmd(Command::AccessPlaceOco { request, evidence });
    assert_eq!(rejection(&events), &Reject::InvalidSignature);
    assert!(resting(&h, &a).is_empty());
}

#[test]
fn a_pair_from_an_account_that_never_declared_is_refused_as_an_order_is() {
    let (mut h, a, _) = funded();
    h.advance(1);
    let undeclared = Client::new(9);
    let events = h.cmd(oco_cmd(&h, &undeclared, undeclared.account, 0, breakout()));
    assert_eq!(rejection(&events), &Reject::Access { reason: AccessReject::EligibilityRequired }, "{events:?}");
    assert!(resting(&h, &a).is_empty());
    assert!(!h.engine.accounts().contains_key(&undeclared.account), "the refusal opens no account");
}

#[test]
fn a_pair_whose_screening_failed_rests_neither_leg_and_uses_its_nonce() {
    let (mut h, a, _) = funded();
    let nonce = h.engine.next_request_nonce(a.account);
    let Command::AccessPlaceOco { request, .. } = oco_cmd(&h, &a, a.account, nonce, breakout()) else {
        unreachable!("a pair command");
    };
    let failed = AccessEvidence::Failed { reason: SourceFailure::Unavailable };
    let refused = Command::AccessPlaceOco { request, evidence: failed };
    let events = h.cmd(refused.clone());
    assert!(matches!(rejection(&events), Reject::Access { .. }), "{events:?}");
    assert!(resting(&h, &a).is_empty(), "neither leg rests");
    assert_eq!(h.engine.next_request_nonce(a.account), nonce + 1, "the signed request used its nonce");
    // The same request cannot be sent again on that nonce.
    assert!(matches!(rejection(&h.cmd(refused)), Reject::InvalidNonce { .. }));
}

#[test]
fn a_pair_needs_two_free_slots() {
    let (mut h, a, _) = funded();
    // A fresh account's volume tier rests at most 25 orders.
    let cap = ACTIVATION_MAX_RESTING_ORDERS[0];
    let full = Reject::TierOrderLimit { tier: 0, max: cap };
    let bids = |n: u64| [limit(n, BTC, Side::Buy, "0.01", "90000"), limit(n + 1, BTC, Side::Buy, "0.01", "89000")];
    for pair in 0..(cap as u64 - 1) / 2 {
        let events = oco(&mut h, &a, bids(pair * 2));
        assert_eq!(accepted(&events).len(), 2, "pair {pair}: {events:?}");
    }
    // One slot is left, which no pair takes and a single order does.
    assert_eq!(resting(&h, &a).len(), cap - 1);
    let events = oco(&mut h, &a, bids(1_000));
    assert_eq!(events, [Event::OrderRejected { account: a.account, client_id: 1_001, reason: full.clone() }]);
    assert_eq!(resting(&h, &a).len(), cap - 1, "neither leg rests");
    let kind = OrderKind::Limit { price: f("88000") };
    let single = accepted(&rest(&mut h, &a, BTC, Side::Buy, "0.01", kind));
    assert_eq!(single.len(), 1);
    // With no slot left a pair is refused on its second leg too.
    let events = oco(&mut h, &a, bids(2_000));
    assert_eq!(events, [Event::OrderRejected { account: a.account, client_id: 2_001, reason: full }], "{events:?}");
    // A cancel of one leg frees both its slots, and two admit a pair.
    let nonce = h.engine.next_request_nonce(a.account);
    h.cmd(a.cancel(nonce, resting(&h, &a)[0]));
    let nonce = h.engine.next_request_nonce(a.account);
    h.cmd(a.cancel(nonce, single[0]));
    assert_eq!(resting(&h, &a).len(), cap - 3);
    assert_paired(&h, &a);
    assert_eq!(accepted(&oco(&mut h, &a, bids(1_000))).len(), 2);
    assert_eq!(resting(&h, &a).len(), cap - 1);
}

#[test]
fn a_pair_against_the_parameters_cap_names_its_second_leg() {
    let (mut h, a, _) = funded();
    // With no volume tier naming a limit, the parameters' cap of 100 applies.
    let mut state = serde_json::to_value(&h.engine).expect("the engine encodes");
    unname_tier_limits(&mut state);
    h.engine = serde_json::from_value(state).expect("the patched state decodes");
    h.engine.restore_indexes();
    let cap = DEFAULT_MAX_RESTING_ORDERS;
    let bids = |n: u64| [limit(n, BTC, Side::Buy, "0.01", "90000"), limit(n + 1, BTC, Side::Buy, "0.01", "89000")];
    for pair in 0..(cap as u64 - 1) / 2 {
        let events = oco(&mut h, &a, bids(pair * 2));
        assert_eq!(accepted(&events).len(), 2, "pair {pair}: {events:?}");
    }
    // One place is left after a single order, which no pair takes and another single order does.
    let single = |h: &mut Harness, price: &str| {
        let kind = OrderKind::Limit { price: f(price) };
        accepted(&rest(h, &a, BTC, Side::Buy, "0.01", kind)).len()
    };
    assert_eq!(single(&mut h, "88000"), 1);
    let events = oco(&mut h, &a, bids(1_000));
    let full = Reject::TooManyOrders { max: cap };
    assert_eq!(events, [Event::OrderRejected { account: a.account, client_id: 1_001, reason: full }], "{events:?}");
    assert_eq!(resting(&h, &a).len(), cap - 1, "neither leg rests");
    assert_eq!(single(&mut h, "87000"), 1, "a single order takes the last place");
}

/// `state` with every volume tier's resting-order limit left unnamed.
fn unname_tier_limits(state: &mut serde_json::Value) {
    match state {
        serde_json::Value::Object(map) => {
            for (key, value) in map.iter_mut() {
                match value {
                    serde_json::Value::Array(tiers) if key.contains("tier") => {
                        for tier in tiers.iter_mut().filter_map(serde_json::Value::as_object_mut) {
                            if let Some(limit) = tier.get_mut("max_resting_orders") {
                                *limit = 0.into();
                            }
                        }
                    }
                    other => unname_tier_limits(other),
                }
            }
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(unname_tier_limits),
        _ => {}
    }
}

#[test]
fn a_fill_of_either_leg_cancels_the_other() {
    for (mid, filled, left) in [("101500", 0, 1), ("98500", 1, 0)] {
        let (mut h, a, _) = funded();
        let ids = accepted(&oco(&mut h, &a, breakout()));
        let events = calm(&mut h, mid);
        let fill = only_fill(&events);
        assert_eq!(fill.order_id, ids[filled], "{events:?}");
        assert_eq!(cancelled(&events), [(ids[left], CancelReason::Linked)], "{events:?}");
        let fill_at = events.iter().position(|event| matches!(event, Event::Fill(_))).unwrap();
        let cancel_at = events.iter().position(|event| matches!(event, Event::OrderCancelled { .. })).unwrap();
        assert!(fill_at < cancel_at, "the partner is cancelled after the fill: {events:?}");
        assert!(resting(&h, &a).is_empty());
        assert_eq!(h.engine.accounts()[&a.account].positions[&BTC].qty.signum(), if filled == 0 { 1 } else { -1 });
        // The cancelled leg no longer fills: a price through its trigger fills nothing.
        let far = if filled == 0 { "98000" } else { "102000" };
        assert!(!calm(&mut h, far).iter().any(|event| matches!(event, Event::Fill(_))));
    }
}

#[test]
fn a_price_through_both_legs_fills_the_first_and_cancels_the_second() {
    let (mut h, a, _) = funded();
    // The first leg's trigger is the farther, so the order of the legs, not of the triggers, decides.
    let legs = [stop(11, BTC, Side::Buy, "0.1", "101000"), stop(12, BTC, Side::Buy, "0.1", "100500")];
    let ids = accepted(&oco(&mut h, &a, legs));
    let events = calm(&mut h, "101500");
    assert_eq!(only_fill(&events).order_id, ids[0], "{events:?}");
    assert_eq!(cancelled(&events), [(ids[1], CancelReason::Linked)]);
    assert_eq!(h.engine.accounts()[&a.account].positions[&BTC].qty, f("0.1"));
}

/// A price through both legs runs unit by unit on two engines. One stores its derived indexes between units, and the
/// other rebuilds them before each unit. Both take the same units, so neither walk visits the leg that the first fill
/// cancelled.
#[test]
fn a_price_through_both_legs_walked_unit_by_unit_never_visits_the_cancelled_leg() {
    let (mut h, a, _) = funded();
    let legs = [stop(11, BTC, Side::Buy, "0.1", "101000"), stop(12, BTC, Side::Buy, "0.1", "100500")];
    let ids = accepted(&oco(&mut h, &a, legs));
    h.advance(MOVE_WINDOW_MS + 1);
    let (mut kept, mut rebuilt) = (copy(&h.engine), copy(&h.engine));
    let events = h.price(BTC, "101500");
    assert_eq!(cancelled(&events), [(ids[1], CancelReason::Linked)]);
    let sequenced = h.log.last().expect("the price").clone();
    let walked = step_through(&mut kept, &sequenced, None, true, false);
    let cold = step_through(&mut rebuilt, &sequenced, None, true, true);
    assert_eq!((&walked.events, &cold.events), (&events, &events));
    assert_eq!((walked.units, &walked.trace), (cold.units, &cold.trace), "the walk's units");
}

#[test]
fn a_leg_the_price_has_already_reached_fills_at_placement_and_cancels_the_other() {
    // A buy limit above the index is marketable, as the first leg and as the second.
    for marketable_first in [true, false] {
        let (mut h, a, _) = funded();
        let marketable = limit(11, BTC, Side::Buy, "0.1", "100500");
        let parked = limit(12, BTC, Side::Buy, "0.1", "90000");
        let legs = if marketable_first { [marketable, parked] } else { [parked, marketable] };
        let events = oco(&mut h, &a, legs);
        let ids = accepted(&events);
        let (filled, left) = if marketable_first { (0, 1) } else { (1, 0) };
        assert_eq!(only_fill(&events).order_id, ids[filled], "{events:?}");
        assert_eq!(cancelled(&events), [(ids[left], CancelReason::Linked)], "{events:?}");
        assert!(resting(&h, &a).is_empty());
    }
}

#[test]
fn a_cancel_of_either_leg_cancels_both() {
    let (mut h, a, _) = funded();
    let ids = accepted(&oco(&mut h, &a, breakout()));
    let nonce = h.engine.next_request_nonce(a.account);
    let events = h.cmd(a.cancel(nonce, ids[1]));
    assert_eq!(cancelled(&events), [(ids[1], CancelReason::Client), (ids[0], CancelReason::Linked)], "{events:?}");
    assert!(resting(&h, &a).is_empty());
    let nonce = h.engine.next_request_nonce(a.account);
    assert_eq!(rejection(&h.cmd(a.cancel(nonce, ids[0]))), &Reject::UnknownOrder);
    // The other leg cancels both the same way.
    let ids = accepted(&oco(&mut h, &a, breakout()));
    let nonce = h.engine.next_request_nonce(a.account);
    let events = h.cmd(a.cancel(nonce, ids[0]));
    assert_eq!(cancelled(&events), [(ids[0], CancelReason::Client), (ids[1], CancelReason::Linked)], "{events:?}");
    assert!(resting(&h, &a).is_empty());
}

#[test]
fn a_cancel_all_cancels_each_leg_once_and_leaves_no_order_behind() {
    let (mut h, a, _) = funded();
    let ids = accepted(&oco(&mut h, &a, breakout()));
    let nonce = h.engine.next_request_nonce(a.account);
    let events = h.cmd(common::batch::cancel_all(&a, a.account, nonce));
    assert_eq!(cancelled(&events), [(ids[0], CancelReason::Client), (ids[1], CancelReason::Client)], "{events:?}");
    assert!(resting(&h, &a).is_empty());
}

#[test]
fn a_pair_of_reduce_only_exits_fills_one_clamped_to_the_position_and_cancels_the_other() {
    let (mut h, a, _) = funded();
    only_fill(&trade(&mut h, &a, BTC, Side::Buy, "1", "100000"));
    // Each leg alone is below the position: the take profit fills and the stop loss goes.
    let exits =
        [reducing(limit(11, BTC, Side::Sell, "0.5", "102000")), reducing(stop(12, BTC, Side::Sell, "0.5", "98000"))];
    let ids = accepted(&oco(&mut h, &a, exits));
    let events = calm(&mut h, "102500");
    assert_eq!((only_fill(&events).order_id, only_fill(&events).qty), (ids[0], f("0.5")), "{events:?}");
    assert_eq!(cancelled(&events), [(ids[1], CancelReason::Linked)]);
    assert_eq!(h.engine.accounts()[&a.account].positions[&BTC].qty, f("0.5"));
    // Legs sized past the position fill what is left of it, as a single reduce-only order does.
    let exits =
        [reducing(limit(13, BTC, Side::Sell, "2", "103000")), reducing(stop(14, BTC, Side::Sell, "2", "97000"))];
    let ids = accepted(&oco(&mut h, &a, exits));
    let events = calm(&mut h, "103500");
    assert_eq!((only_fill(&events).order_id, only_fill(&events).qty), (ids[0], f("0.5")), "{events:?}");
    assert_eq!(cancelled(&events), [(ids[1], CancelReason::Linked)]);
    assert!(!h.engine.accounts()[&a.account].positions.contains_key(&BTC));
}

#[test]
fn a_leg_that_cannot_fill_cancels_both() {
    let (mut h, a, _) = funded();
    only_fill(&trade(&mut h, &a, BTC, Side::Buy, "1", "100000"));
    let exits =
        [reducing(limit(11, BTC, Side::Sell, "1", "102000")), reducing(stop(12, BTC, Side::Sell, "1", "98000"))];
    let ids = accepted(&oco(&mut h, &a, exits));
    // Closing the position leaves nothing for the exits to reduce, so the first one reached cannot fill.
    only_fill(&trade(&mut h, &a, BTC, Side::Sell, "1", "100000"));
    let events = calm(&mut h, "102500");
    assert_eq!(cancelled(&events), [(ids[0], CancelReason::Unfillable), (ids[1], CancelReason::Linked)], "{events:?}");
    assert!(resting(&h, &a).is_empty());
}

#[test]
fn a_leg_that_fills_only_its_closing_slice_cancels_the_other() {
    let (mut h, a, _) = funded();
    fund(&mut h, &a, "100000000");
    only_fill(&trade(&mut h, &a, BTC, Side::Buy, "100", "100000"));
    // A spread of almost the whole price puts a reversal over BTC's close-spread ceiling, which a pure close
    // stays under. A listing may not be moved so, so the market's bands are patched in the state.
    let mut state = serde_json::to_value(&h.engine).expect("the engine encodes");
    state["markets"]["1"]["spec"]["spread_tiers"] = serde_json::to_value([SpreadTier::bps(None, 9_999)]).unwrap();
    h.engine = serde_json::from_value(state).expect("the patched state decodes");
    h.engine.restore_indexes();
    let reversal = trade(&mut h, &a, BTC, Side::Sell, "150", "100000");
    assert!(matches!(rejection(&reversal), Reject::CloseSpreadCeiling { .. }), "{reversal:?}");
    // The first leg reverses the long, which the ceiling refuses, so the triggered leg fills the 100 units that
    // close it and is cancelled for the rest.
    let legs = [stop(11, BTC, Side::Sell, "150", "99999"), limit(12, BTC, Side::Sell, "10", "110000")];
    let ids = accepted(&oco(&mut h, &a, legs));
    let events = h.price(BTC, "99999");
    let fill = only_fill(&events);
    assert_eq!((fill.order_id, fill.qty, fill.position), (ids[0], f("100"), f("0")), "{events:?}");
    assert_eq!(cancelled(&events), [(ids[0], CancelReason::Unfillable), (ids[1], CancelReason::Linked)], "{events:?}");
    assert!(resting(&h, &a).is_empty());
}

#[test]
fn a_session_key_places_a_pair_on_its_own_nonce_sequence() {
    let (mut h, a, key) = funded();
    let cmd = register(&h, &a, &key, h.ts + 3_600_000);
    h.cmd(cmd);
    let nonce = h.engine.next_request_nonce(key.account);
    let events = h.cmd(oco_cmd(&h, &key, a.account, nonce, breakout()));
    assert_eq!(accepted(&events).len(), 2, "{events:?}");
    assert_eq!(h.engine.next_request_nonce(key.account), nonce + 1);
}

#[test]
fn the_root_binds_each_legs_link() {
    let (mut h, a, _) = funded();
    let ids = accepted(&oco(&mut h, &a, breakout()));
    let (order, partner) = (ids[0].to_string(), ids[1]);
    let account = a.account.to_string();
    let unchanged = h.engine.state_root();
    let root_with = |link: Option<u64>| {
        let mut state = serde_json::to_value(&h.engine).expect("the engine encodes");
        let order = state["accounts"][&account]["orders"][&order].as_object_mut().expect("the order rests");
        match link {
            Some(link) => order.insert("link".into(), link.into()),
            None => order.remove("link"),
        };
        let mut engine: engine_core::Engine = serde_json::from_value(state).expect("the patched state decodes");
        engine.state_root()
    };
    assert_eq!(root_with(Some(partner)), unchanged, "the encoding carries the whole state");
    assert_ne!(root_with(Some(partner + 1)), unchanged, "the root leaves a link out");
    assert_ne!(root_with(None), unchanged, "the root leaves a link out");
}

/// Runs a three-for-four split of AAPL, which scales every price by 4/3, and returns the events of the price
/// that applies it.
fn split_aapl(h: &mut Harness) -> Vec<Event> {
    let split = CorporateAction {
        id: "oco".into(),
        market: AAPL,
        previous_close: ny(2026, 10, 28, 16, 0),
        ex_open: ny(2026, 10, 29, 9, 30),
        adjustment: Adjustment::Split { new_units: 3, old_units: 4 },
    };
    assert!(h.operate(AdminCommand::ScheduleCorporateAction(split)).contains(&Event::AdminApplied));
    h.advance_to(ny(2026, 10, 29, 9, 30));
    h.price(AAPL, "106.666666667")
}

#[test]
fn a_split_scales_a_pair_it_keeps_and_cancels_both_legs_when_it_rounds_one_to_nothing() {
    let (mut h, a, _) = funded();
    h.price(AAPL, "80");
    // A pair a split scales, and a pair with a leg of one raw unit, which the split rounds to nothing, in each
    // position.
    let dust = |client_id| reducing(limit(client_id, AAPL, Side::Sell, "0.000000001", "90"));
    let pairs = [
        [limit(11, AAPL, Side::Buy, "1", "70"), limit(12, AAPL, Side::Sell, "1", "90")],
        [dust(13), limit(14, AAPL, Side::Buy, "1", "50")],
        [limit(15, AAPL, Side::Buy, "1", "60"), dust(16)],
    ];
    let ids: Vec<Vec<u64>> = pairs
        .into_iter()
        .map(|legs| {
            let events = oco(&mut h, &a, legs);
            assert_eq!(accepted(&events).len(), 2, "{events:?}");
            accepted(&events)
        })
        .collect();
    let events = split_aapl(&mut h);
    // The leg the split rounds away goes as `split` and the one it takes with it as `linked`, in either position.
    let expected = [
        (ids[1][0], CancelReason::Split),
        (ids[1][1], CancelReason::Linked),
        (ids[2][0], CancelReason::Linked),
        (ids[2][1], CancelReason::Split),
    ];
    assert_eq!(cancelled(&events), expected, "{events:?}");
    let orders = &h.engine.accounts()[&a.account].orders;
    assert_eq!(orders.keys().copied().collect::<Vec<_>>(), ids[0]);
    assert_eq!((orders[&ids[0][0]].link, orders[&ids[0][1]].link), (Some(ids[0][1]), Some(ids[0][0])));
    assert_paired(&h, &a);
    assert_eq!(orders[&ids[0][0]].kind, OrderKind::Limit { price: f("93.333333333") });
    assert_eq!(orders[&ids[0][1]].kind, OrderKind::Limit { price: f("120") });
}
