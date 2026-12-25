//! The levels a reopening's triggered orders attach: from `V115` they fire among the reopening's closes, not inside
//! the fill that attached them.

use engine_core::command::OrderKind;
use engine_core::event::Event;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;

use crate::common::close_spread::trade;
use crate::common::events::{fills, only_fill};
use crate::common::levels::{levels, order_with, set};
use crate::common::micro::replay_both_ways;
use crate::common::pre_open::{
    ROLLBACK_MS, accepted, genesis_from_version, genesis_naming_at, resume, rollback, tuesday, windows,
};
use crate::common::toxicity::v54_params;
use crate::common::weekend::{OIL, client};
use crate::common::{BTC, f};

/// A's limit buy names a stop loss that the reopening price passes, and B's market buy waits in the window: each
/// fill's account (A's or not) and whether it closes the position, in order.
fn fills_of_a_triggered_limit_naming_a_passed_stop(version: ProtocolVersion) -> Vec<(bool, bool)> {
    let (mut h, a, b) = genesis_from_version(version, v54_params());
    h.advance_to(tuesday(10, 0));
    h.price(OIL, "70");
    let named = levels(None, Some("67.5"));
    let limit = order_with(&mut h, &a, OIL, Side::Buy, "100", OrderKind::Limit { price: f("69") }, false, named);
    accepted(&limit);
    h.advance_to(tuesday(16, 56));
    accepted(&trade(&mut h, &b, OIL, Side::Buy, "100", "70"));
    h.advance_to(tuesday(17, 0));
    let events = h.price(OIL, "65");
    assert!(events.iter().any(|e| matches!(e, Event::MarketReopened { .. })), "{events:?}");
    // (the fill is A's, the fill closes: A's stop loss is the one fill that reduces)
    let order: Vec<_> =
        fills(&events).iter().map(|fill| (fill.account == a.account, fill.position.is_zero())).collect();
    replay_both_ways(&h.log);
    order
}

#[test]
fn a_triggered_limits_stop_loss_fires_after_the_last_order_not_inside_its_fill() {
    // A's limit fills, B's market buy fills, then A's stop loss closes A.
    let order = fills_of_a_triggered_limit_naming_a_passed_stop(ProtocolVersion::LATEST);
    assert_eq!(order, [(true, false), (false, false), (true, true)]);
}

#[test]
fn before_v115_a_triggered_limits_stop_loss_fires_inside_its_fill() {
    let order = fills_of_a_triggered_limit_naming_a_passed_stop(ProtocolVersion::V112);
    assert_eq!(order, [(true, false), (true, true), (false, false)]);
}

/// Z's triggered limit names a stop loss that the reopening price reaches at stress level 0, then Y's buy takes the
/// house to level 1, where two older stop losses are within reach: each fill's account (Z's or not) and whether it
/// closes the position, in order.
fn fills_of_a_fill_that_moves_the_stress_level(version: ProtocolVersion) -> Vec<(bool, bool)> {
    // House NAV of 100m and a 50% BTC cap, and level 1 at 80% use.
    let (mut h, _, _) = genesis_naming_at(version, Some(windows()));
    let (c, d, x) = (client(&mut h, 3, "10000000"), client(&mut h, 4, "10000000"), client(&mut h, 5, "10000000"));
    let (y, z) = (client(&mut h, 6, "10000000"), client(&mut h, 7, "10000000"));
    h.price(BTC, "101000");
    only_fill(&trade(&mut h, &x, BTC, Side::Sell, "105", "101000"));
    only_fill(&trade(&mut h, &c, BTC, Side::Buy, "210", "101000"));
    only_fill(&trade(&mut h, &d, BTC, Side::Buy, "210", "101000"));
    let (checkpoint, now) = (h.log.len() as u64 - 1, h.ts);
    resume(&mut h, rollback(checkpoint, now - 1_000, now));
    // The older stops are set in the window; Z's limit, with its stop, is placed before Y's buy.
    for older in [&c, &d] {
        assert!(!set(&mut h, older, BTC, levels(None, Some("99930"))).is_empty());
    }
    let kind = OrderKind::Limit { price: f("100500") };
    let limit = order_with(&mut h, &z, BTC, Side::Buy, "1", kind, false, levels(None, Some("99995")));
    accepted(&limit);
    accepted(&trade(&mut h, &y, BTC, Side::Buy, "105", "101000"));
    h.advance_to(now + ROLLBACK_MS);
    let events = h.price(BTC, "100000");
    assert!(events.contains(&Event::StressChanged { market: BTC, level: 1 }), "{events:?}");
    replay_both_ways(&h.log);
    fills(&events).iter().map(|fill| (fill.account == z.account, fill.position.is_zero())).collect()
}

#[test]
fn a_stop_loss_a_triggered_limit_names_fires_after_older_ones_a_later_fill_brings_within_reach() {
    // Z's limit, Y's buy, the two older stops, then Z's stop loss, set last.
    let order = fills_of_a_fill_that_moves_the_stress_level(ProtocolVersion::LATEST);
    assert_eq!(order, [(true, false), (false, false), (false, true), (false, true), (true, true)]);
    // Before it Z's stop fired inside its limit's fill, ahead of the older ones.
    let order = fills_of_a_fill_that_moves_the_stress_level(ProtocolVersion::V112);
    assert_eq!(order, [(true, false), (true, true), (false, false), (false, true), (false, true)]);
}
