//! Trailing stops from `V96`, through `Engine::apply`: a position's stop loss as a trail in bps that
//! follows the index's best, its bounds, how it replaces a fixed stop loss, and what fills and closes do
//! to it. A fixed level's own rules are in `levels.rs`.

mod common;

use common::close_spread::{attest, fund, trade};
use common::events::only_fill;
use common::levels::{held, levels, open_with, order_with, refused, removed, set, set_event, trailing, triggered};
use common::session_keys::funded_at;
use common::{BTC, Harness, f};
use engine_core::Fixed;
use engine_core::command::OrderKind;
use engine_core::event::{Event, Reject};
use engine_core::levels::{LevelKind, LevelsRemoved, PositionLevels, Trail};
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;

/// The harness's trailing window for fast moves: a price past it leaves BTC at stress level 0.
const MOVE_WINDOW_MS: i64 = 60_000;

/// BTC priced at `mid` once the fast-move window has passed since the last price, so the move to it
/// raises no stress.
fn calm(h: &mut Harness, mid: &str) -> Vec<Event> {
    h.advance(MOVE_WINDOW_MS + 1);
    h.price(BTC, mid)
}

/// The harness at `V96` with client 1 funded and BTC priced at 100000.
fn trading() -> (Harness, common::Client) {
    let (h, a, _) = funded_at(ProtocolVersion::V96);
    (h, a)
}

/// The stop `a`'s trailing stop in BTC stands at.
fn stop(h: &Harness, a: &common::Client) -> Option<Fixed> {
    h.engine.trailing_stop(a.account, BTC)
}

#[test]
fn a_trailing_stop_follows_a_longs_highs_holds_on_a_pullback_and_fires_at_the_closing_price() {
    let (mut h, a) = trading();
    let events = open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", trailing(None, Some(100)));
    assert_eq!(set_event(&events), trailing(None, Some(100)), "{events:?}");
    assert_eq!(stop(&h, &a), Some(f("99000")));
    assert_eq!(triggered(&calm(&mut h, "101000")), None);
    assert_eq!(stop(&h, &a), Some(f("99990")));
    // A pullback leaves the stop where the high put it.
    assert_eq!(triggered(&calm(&mut h, "100500")), None);
    assert_eq!(stop(&h, &a), Some(f("99990")));
    assert_eq!(triggered(&calm(&mut h, "102000")), None);
    assert_eq!(stop(&h, &a), Some(f("100980")));
    // At 101000 the long closes 1bp lower, above the stop; at 100980 it closes below it.
    assert_eq!(triggered(&calm(&mut h, "101000")), None);
    let events = calm(&mut h, "100980");
    let (kind, order_id) = triggered(&events).expect("the trailing stop fires");
    let fill = only_fill(&events);
    assert_eq!((kind, fill.order_id, fill.qty, fill.position), (LevelKind::StopLoss, order_id, f("1"), f("0")));
    assert_eq!(fill.price, f("100969.902"), "the stop fills at the closing price that reached it");
    assert!(events.contains(&Event::PositionLevelTriggered {
        account: a.account,
        market: BTC,
        level: LevelKind::StopLoss,
        price: f("100980"),
        order_id
    }));
    assert_eq!(removed(&events), LevelsRemoved::StopLoss);
    assert_eq!(held(&h, &a, BTC), None);
    assert!(h.engine.markets()[&BTC].trail_peaks.is_empty(), "the trail leaves no record price behind");
}

#[test]
fn a_shorts_trailing_stop_mirrors_a_longs() {
    let (mut h, a) = trading();
    open_with(&mut h, &a, BTC, Side::Sell, "1", "100000", trailing(None, Some(100)));
    assert_eq!(stop(&h, &a), Some(f("101000")));
    calm(&mut h, "99000");
    assert_eq!(stop(&h, &a), Some(f("99990")));
    assert_eq!(triggered(&calm(&mut h, "99500")), None);
    assert_eq!(stop(&h, &a), Some(f("99990")));
    let events = calm(&mut h, "99990");
    assert_eq!(triggered(&events).map(|(kind, _)| kind), Some(LevelKind::StopLoss));
    assert_eq!(only_fill(&events).price, f("99999.999"));
}

#[test]
fn a_trail_outside_the_minimum_distance_and_the_maximum_or_beside_a_stop_loss_is_refused() {
    let (mut h, a) = trading();
    only_fill(&trade(&mut h, &a, BTC, Side::Buy, "1", "100000"));
    // BTC's minimum level distance is its 20bp ceiling.
    let out_of_range = |bps| Reject::TrailOutOfRange { bps, min_bps: 20, max_bps: 5_000 };
    assert_eq!(refused(&set(&mut h, &a, BTC, trailing(None, Some(19)))), &out_of_range(19));
    assert_eq!(refused(&set(&mut h, &a, BTC, trailing(None, Some(5_001)))), &out_of_range(5_001));
    // A trail of 20bp trails the mid, so its first stop is 20bp below it and inside the closing price's.
    let reference = f("99990");
    let first = f("99800");
    assert_eq!(
        refused(&set(&mut h, &a, BTC, trailing(None, Some(20)))),
        &Reject::LevelTooClose { level: first, min_distance_bps: 20, reference }
    );
    let both = PositionLevels { stop_loss: Some(f("98000")), trail: Some(Trail::named(100)), ..levels(None, None) };
    assert!(matches!(refused(&set(&mut h, &a, BTC, both)), Reject::InvalidOrder { .. }));
    assert_eq!(held(&h, &a, BTC), None);
    // At the widest, and at the narrowest the first stop clears the closing price by the distance.
    assert!(set_event(&set(&mut h, &a, BTC, trailing(None, Some(5_000)))).trail.is_some());
    assert!(set_event(&set(&mut h, &a, BTC, trailing(None, Some(40)))).trail.is_some());
}

#[test]
fn a_trail_before_v96_is_refused() {
    let (mut h, a, _) = funded_at(ProtocolVersion::V95);
    only_fill(&trade(&mut h, &a, BTC, Side::Buy, "1", "100000"));
    assert_eq!(refused(&set(&mut h, &a, BTC, trailing(None, Some(100)))), &Reject::TrailsUnsupported);
    let events = open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", trailing(None, Some(100)));
    assert_eq!(refused(&events), &Reject::TrailsUnsupported);
}

#[test]
fn a_reduce_only_order_naming_a_trail_is_refused() {
    let (mut h, a) = trading();
    only_fill(&trade(&mut h, &a, BTC, Side::Buy, "1", "100000"));
    let kind = OrderKind::Market { quoted: f("100000"), max_slippage_bps: None };
    let events = order_with(&mut h, &a, BTC, Side::Sell, "1", kind, true, trailing(None, Some(100)));
    assert!(matches!(refused(&events), Reject::InvalidOrder { .. }), "{events:?}");
}

#[test]
fn a_trail_and_a_stop_loss_replace_each_other_and_take_one_slot() {
    let (mut h, a) = trading();
    open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", levels(Some("102000"), Some("98000")));
    set(&mut h, &a, BTC, trailing(Some("102000"), Some(100)));
    let held_levels = held(&h, &a, BTC).expect("levels");
    assert_eq!((held_levels.stop_loss, held_levels.trail.map(|trail| trail.bps)), (None, Some(100)));
    assert_eq!(h.engine.accounts()[&a.account].levels.len(), 1, "the trail is the position's one stop loss");
    assert_eq!(h.engine.markets()[&BTC].trail_peaks.held(), 1);
    // A stop loss named in its place releases the trail.
    set(&mut h, &a, BTC, levels(Some("102000"), Some("98000")));
    assert_eq!(held(&h, &a, BTC).map(|levels| levels.trail), Some(None));
    assert!(h.engine.markets()[&BTC].trail_peaks.is_empty());
    // An order naming a trail over a stop loss replaces it and keeps the take profit.
    only_fill(&trade(&mut h, &a, BTC, Side::Buy, "1", "100000"));
    open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", trailing(None, Some(100)));
    let held_levels = held(&h, &a, BTC).expect("levels");
    assert_eq!((held_levels.take_profit, held_levels.stop_loss), (Some(f("102000")), None));
    assert_eq!(h.engine.markets()[&BTC].trail_peaks.held(), 1);
}

#[test]
fn naming_the_same_trail_again_keeps_its_best_and_a_new_one_starts_from_the_index() {
    let (mut h, a) = trading();
    open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", trailing(None, Some(100)));
    calm(&mut h, "101000");
    let before = held(&h, &a, BTC);
    set(&mut h, &a, BTC, trailing(None, Some(100)));
    assert_eq!(held(&h, &a, BTC), before);
    assert_eq!(stop(&h, &a), Some(f("99990")));
    set(&mut h, &a, BTC, trailing(None, Some(200)));
    assert_eq!(stop(&h, &a), Some(f("98980")));
    assert_eq!(h.engine.markets()[&BTC].trail_peaks.held(), 1);
}

#[test]
fn an_add_and_a_partial_close_keep_the_trail_and_a_full_close_removes_it() {
    let (mut h, a) = trading();
    open_with(&mut h, &a, BTC, Side::Buy, "2", "100000", trailing(None, Some(100)));
    calm(&mut h, "101000");
    let before = held(&h, &a, BTC);
    only_fill(&trade(&mut h, &a, BTC, Side::Buy, "1", "101000"));
    only_fill(&trade(&mut h, &a, BTC, Side::Sell, "1", "101000"));
    assert_eq!(held(&h, &a, BTC), before, "the same trail over the position's new size");
    assert_eq!(stop(&h, &a), Some(f("99990")));
    let events = trade(&mut h, &a, BTC, Side::Sell, "2", "101000");
    assert_eq!(removed(&events), LevelsRemoved::Closed);
    assert!(h.engine.markets()[&BTC].trail_peaks.is_empty());
}

#[test]
fn a_raised_stress_level_fires_a_trailing_stop_at_the_next_price_with_the_index_unchanged() {
    let (mut h, a) = trading();
    open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", trailing(None, Some(100)));
    // At level 0 the close pays 1bp; level 1 adds 5bp and doubles the band, 7bp in all, so at 99,060 the
    // long closes at 99,050 above its stop of 99,000 at level 0 and 98,990 below it at level 1.
    assert_eq!(triggered(&calm(&mut h, "99060")), None);
    let events = h.operate(engine_core::command::AdminCommand::SetStressFloor { market: Some(BTC), level: 1 });
    assert_eq!(triggered(&events), None);
    let events = h.price(BTC, "99060");
    assert_eq!(triggered(&events).map(|(kind, _)| kind), Some(LevelKind::StopLoss));
    assert_eq!(stop(&h, &a), None);
}

#[test]
fn a_reversal_removes_the_trail() {
    let (mut h, a) = trading();
    open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", trailing(None, Some(100)));
    let events = trade(&mut h, &a, BTC, Side::Sell, "2", "100000");
    assert_eq!(removed(&events), LevelsRemoved::Reversed);
    assert!(h.engine.markets()[&BTC].trail_peaks.is_empty());
}

#[test]
fn a_resting_entry_order_names_a_trail_that_attaches_at_its_fill() {
    let (mut h, a) = trading();
    let kind = OrderKind::Limit { price: f("99000") };
    let events = order_with(&mut h, &a, BTC, Side::Buy, "1", kind, false, trailing(None, Some(100)));
    assert!(events.iter().any(|e| matches!(e, Event::OrderAccepted { .. })), "{events:?}");
    assert!(h.engine.markets()[&BTC].trail_peaks.is_empty(), "nothing follows while the order rests");
    // The order's own price is its reference: 100bp below it clears the minimum distance. The fill's
    // index is the first best.
    calm(&mut h, "98980");
    let held_levels = held(&h, &a, BTC).expect("the fill attached the trail");
    assert!(held_levels.trail.is_some_and(|trail| trail.attached()), "{held_levels:?}");
    assert_eq!(stop(&h, &a), Some(f("97990.2")));
    calm(&mut h, "99500");
    assert_eq!(stop(&h, &a), Some(f("98505")));
    assert_eq!(h.engine.markets()[&BTC].trail_peaks.held(), 1);
}

#[test]
fn a_resting_order_whose_trail_is_inside_the_distance_is_refused() {
    let (mut h, a) = trading();
    let kind = OrderKind::Limit { price: f("99000") };
    let events = order_with(&mut h, &a, BTC, Side::Buy, "1", kind, false, trailing(None, Some(10)));
    assert_eq!(refused(&events), &Reject::TrailOutOfRange { bps: 10, min_bps: 20, max_bps: 5_000 });
}

/// The state root of `h`'s engine with `patch` applied to its encoding, the engine itself unchanged.
fn root_patched(h: &Harness, patch: impl FnOnce(&mut serde_json::Value)) -> [u8; 32] {
    let mut state = serde_json::to_value(&h.engine).expect("the engine encodes");
    patch(&mut state);
    let mut engine: engine_core::Engine = serde_json::from_value(state).expect("the patched state decodes");
    engine.state_root()
}

#[test]
fn the_root_binds_each_record_price_a_positions_trail_and_a_resting_orders_trail() {
    let (mut h, a) = trading();
    open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", trailing(None, Some(100)));
    let kind = OrderKind::Limit { price: f("90000") };
    order_with(&mut h, &a, BTC, Side::Buy, "1", kind, false, trailing(None, Some(100)));
    let unchanged = root_patched(&h, |_| {});
    assert_eq!(unchanged, h.engine.state_root(), "the encoding carries the whole state");
    let account = a.account.to_string();
    let changes = [
        (
            "a record price",
            root_patched(&h, |s| s["markets"]["1"]["trail_peaks"]["highs"]["1"]["price"] = "99999".into()),
        ),
        ("a stop count", root_patched(&h, |s| s["markets"]["1"]["trail_peaks"]["highs"]["1"]["stops"] = 2.into())),
        ("a trail's bps", root_patched(&h, |s| s["accounts"][&account]["levels"]["1"]["trail"]["bps"] = 101.into())),
        (
            "an order's trail",
            root_patched(&h, |s| {
                let orders = s["accounts"][&account]["orders"].as_object_mut().expect("an order rests");
                orders.values_mut().for_each(|order| order["trail_bps"] = 101.into());
            }),
        ),
    ];
    for (what, root) in changes {
        assert_ne!(root, unchanged, "the root leaves {what} out");
    }
}

#[test]
fn a_new_high_moves_the_root_through_the_markets_record_prices_and_leaves_the_levels_as_they_were() {
    let (mut h, a) = trading();
    open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", trailing(None, Some(100)));
    let (before, before_levels) = (h.engine.state_root(), held(&h, &a, BTC));
    calm(&mut h, "101000");
    assert_ne!(before, h.engine.state_root());
    // The position's levels are what they were: only the market's record prices moved.
    assert_eq!(held(&h, &a, BTC), before_levels, "a new high rewrites no stop");
    let peaks: Vec<_> = h.engine.markets()[&BTC].trail_peaks.side(true).values().copied().collect();
    assert_eq!(peaks.len(), 1);
    assert_eq!(peaks[0].price, f("101000"));
    assert_eq!(peaks[0].stops, 1);
}

/// `h`'s engine with BTC's market holding as many trailing stops as it takes, by the count its record prices
/// keep.
fn market_at_the_cap(h: &mut Harness) {
    let mut state = serde_json::to_value(&h.engine).expect("the engine encodes");
    state["markets"]["1"]["trail_peaks"]["held"] = engine_core::levels::MAX_TRAILS_PER_MARKET.into();
    h.engine = serde_json::from_value(state).expect("the patched state decodes");
    h.engine.restore_indexes();
}

#[test]
fn a_new_trail_is_refused_at_the_cap_but_a_held_trail_may_move_and_a_reversal_frees_its_place() {
    let (mut h, a, other) = funded_at(ProtocolVersion::V96);
    attest(&mut h, &other);
    fund(&mut h, &other, "100000");
    open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", trailing(None, Some(100)));
    market_at_the_cap(&mut h);
    let full = Reject::TooManyTrails { max: engine_core::levels::MAX_TRAILS_PER_MARKET };
    let kind = OrderKind::Market { quoted: f("100000"), max_slippage_bps: None };
    // Another account's new trail, by request or on an order, finds no place.
    let events = open_with(&mut h, &other, BTC, Side::Buy, "1", "100000", trailing(None, Some(100)));
    assert_eq!(refused(&events), &full);
    only_fill(&trade(&mut h, &other, BTC, Side::Buy, "1", "100000"));
    assert_eq!(refused(&set(&mut h, &other, BTC, trailing(None, Some(100)))), &full);
    let events = order_with(
        &mut h,
        &other,
        BTC,
        Side::Buy,
        "1",
        OrderKind::Limit { price: f("99000") },
        false,
        trailing(None, Some(100)),
    );
    assert_eq!(refused(&events), &full);
    // A's trail moves, and a reversal naming one replaces it, as neither takes a place.
    assert_eq!(set_event(&set(&mut h, &a, BTC, trailing(None, Some(200)))), trailing(None, Some(200)));
    let events = order_with(&mut h, &a, BTC, Side::Sell, "2", kind, false, trailing(None, Some(100)));
    assert_eq!(set_event(&events), trailing(None, Some(100)), "{events:?}");
    assert_eq!(h.engine.markets()[&BTC].trail_peaks.held(), engine_core::levels::MAX_TRAILS_PER_MARKET);
}

#[test]
fn a_resting_orders_trail_that_finds_the_market_full_at_its_fill_leaves_the_stop_the_position_held() {
    let (mut h, a) = trading();
    open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", levels(None, Some("98000")));
    let limit = OrderKind::Limit { price: f("99000") };
    order_with(&mut h, &a, BTC, Side::Buy, "1", limit, false, trailing(None, Some(100)));
    market_at_the_cap(&mut h);
    let events = calm(&mut h, "98980");
    assert_eq!(only_fill(&events).position, f("2"), "{events:?}");
    let dropped = events.iter().find_map(|event| match event {
        Event::PositionLevelsRemoved { trail_bps, reason, .. } => Some((*trail_bps, *reason)),
        _ => None,
    });
    assert_eq!(dropped, Some((Some(100), LevelsRemoved::TooManyTrails)), "{events:?}");
    assert_eq!(held(&h, &a, BTC), Some(levels(None, Some("98000"))), "the fixed stop stays");
}

#[test]
fn a_resting_orders_trail_whose_first_stop_is_no_valid_price_at_its_fill_leaves_the_stop_the_position_held() {
    let (mut h, a) = trading();
    calm(&mut h, "600000000");
    open_with(&mut h, &a, BTC, Side::Sell, "0.0001", "600000000", levels(None, Some("950000000")));
    // At placement the trail's first stop, 900000000 from the mid, is a valid price.
    let limit = OrderKind::Limit { price: f("610000000") };
    let events = order_with(&mut h, &a, BTC, Side::Sell, "0.0001", limit, false, trailing(None, Some(5_000)));
    assert!(events.iter().any(|e| matches!(e, Event::OrderAccepted { .. })), "{events:?}");
    // The fill's index of 800000000 gives a first stop of 1200000000, past `Fixed::MAX_INPUT`.
    let events = calm(&mut h, "800000000");
    assert_eq!(only_fill(&events).position, f("-0.0002"), "{events:?}");
    let dropped = events.iter().find_map(|event| match event {
        Event::PositionLevelsRemoved { trail_bps, reason, .. } => Some((*trail_bps, *reason)),
        _ => None,
    });
    assert_eq!(dropped, Some((Some(5_000), LevelsRemoved::TrailUnpriceable)), "{events:?}");
    assert_eq!(held(&h, &a, BTC), Some(levels(None, Some("950000000"))), "the fixed stop stays");
    assert!(h.engine.markets()[&BTC].trail_peaks.is_empty(), "no record price is allocated");
    assert_eq!(h.engine.markets()[&BTC].trail_peaks.held(), 0);
}

#[test]
fn a_market_order_naming_a_trail_out_of_range_is_refused_even_when_it_only_reduces() {
    let (mut h, a) = trading();
    only_fill(&trade(&mut h, &a, BTC, Side::Buy, "2", "100000"));
    let kind = OrderKind::Market { quoted: f("100000"), max_slippage_bps: None };
    let events = order_with(&mut h, &a, BTC, Side::Sell, "1", kind, false, trailing(None, Some(5_001)));
    assert_eq!(refused(&events), &Reject::TrailOutOfRange { bps: 5_001, min_bps: 20, max_bps: 5_000 });
    assert_eq!(h.engine.accounts()[&a.account].positions[&BTC].qty, f("2"), "nothing filled");
}
