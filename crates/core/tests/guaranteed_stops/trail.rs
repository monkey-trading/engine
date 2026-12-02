//! A guaranteed stop and a trailing stop: each replaces the other, and neither is ever both.

use crate::common::guaranteed::{SPEC, funded_with};
use crate::common::levels::{guaranteed, held, open_with, refused, set, trailing};
use crate::common::{BTC, f};
use engine_core::Fixed;
use engine_core::event::{Event, Reject};
use engine_core::guaranteed_stop::GuaranteedStopSpec;
use engine_core::levels::PositionLevels;
use engine_core::types::Side;

const SMALL: GuaranteedStopSpec = GuaranteedStopSpec { cap_bps: 1, ..SPEC };

/// A trail flagged guaranteed, which no struct signs.
fn guaranteed_trail() -> PositionLevels {
    PositionLevels { guaranteed: true, ..trailing(None, Some(100)) }
}

fn unavailable(events: &[Event]) -> bool {
    matches!(refused(events), Reject::GuaranteedStopUnavailable { .. })
}

#[test]
fn a_guaranteed_trailing_stop_is_refused_on_an_order_and_on_a_request() {
    let (mut h, a, _) = funded_with(SPEC, 1_000);
    let nonce = h.engine.next_request_nonce(a.account);
    let events = open_with(&mut h, &a, BTC, Side::Buy, "0.5", "100000", guaranteed_trail());
    assert!(unavailable(&events), "{events:?}");
    open_with(&mut h, &a, BTC, Side::Buy, "0.5", "100000", trailing(None, None));
    let events = set(&mut h, &a, BTC, guaranteed_trail());
    assert!(unavailable(&events), "{events:?}");
    // Neither refusal used a nonce: only the one fill between them did.
    assert_eq!(h.engine.next_request_nonce(a.account), nonce + 1);
    assert!(held(&h, &a, BTC).is_none());
}

#[test]
fn a_trail_replaces_a_held_guarantee_and_a_guarantee_replaces_a_held_trail() {
    let (mut h, a, _) = funded_with(SPEC, 1_000);
    open_with(&mut h, &a, BTC, Side::Buy, "0.5", "100000", guaranteed("98000"));
    assert_ne!(h.engine.markets()[&BTC].guaranteed_notional, Fixed::ZERO);
    let events = set(&mut h, &a, BTC, trailing(None, Some(200)));
    assert!(events.iter().any(|e| matches!(e, Event::PositionLevelsSet { .. })), "{events:?}");
    let held_now = held(&h, &a, BTC).expect("levels held");
    assert!(held_now.trail.is_some() && !held_now.guaranteed, "{held_now:?}");
    assert_eq!(h.engine.markets()[&BTC].guaranteed_notional, Fixed::ZERO);
    assert!(h.engine.guaranteed_notional_matches());
    let events = set(&mut h, &a, BTC, guaranteed("98000"));
    assert!(events.iter().any(|e| matches!(e, Event::PositionLevelsSet { .. })), "{events:?}");
    let held_now = held(&h, &a, BTC).expect("levels held");
    assert!(held_now.trail.is_none() && held_now.guaranteed, "{held_now:?}");
    assert_ne!(h.engine.markets()[&BTC].guaranteed_notional, Fixed::ZERO);
    assert!(h.engine.guaranteed_notional_matches());
}

#[test]
fn an_order_naming_a_trail_is_not_held_to_the_cap_of_the_guarantee_it_replaces() {
    let (mut h, a, _) = funded_with(SMALL, 1_000);
    open_with(&mut h, &a, BTC, Side::Buy, "0.5", "100000", guaranteed("98000"));
    // 1.1 BTC at the 98000 stop would be $107.8k, past the cap, but the trail leaves no guarantee.
    let events = open_with(&mut h, &a, BTC, Side::Buy, "0.6", "100000", trailing(None, Some(200)));
    assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
    assert_eq!(h.engine.accounts()[&a.account].positions[&BTC].qty, f("1.1"));
    assert_eq!(h.engine.markets()[&BTC].guaranteed_notional, Fixed::ZERO);
    assert!(h.engine.guaranteed_notional_matches());
}

#[test]
fn a_resting_orders_trail_that_cannot_attach_leaves_the_guarantee_the_position_held() {
    let (mut h, a, _) = funded_with(SPEC, 1_000);
    open_with(&mut h, &a, BTC, Side::Buy, "0.5", "100000", guaranteed("98000"));
    let limit = engine_core::command::OrderKind::Limit { price: f("99000") };
    let named = trailing(None, Some(100));
    let order = crate::common::levels::order_with(&mut h, &a, BTC, Side::Buy, "0.5", limit, false, named);
    assert!(order.iter().any(|e| matches!(e, Event::OrderAccepted { .. })), "{order:?}");
    // The market's trails are all taken when the order fills.
    let mut state = serde_json::to_value(&h.engine).expect("the engine encodes");
    state["markets"]["1"]["trail_peaks"]["held"] = engine_core::levels::MAX_TRAILS_PER_MARKET.into();
    h.engine = serde_json::from_value(state).expect("the patched state decodes");
    h.engine.restore_indexes();
    h.advance(61_000);
    let events = h.price(BTC, "98980");
    assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
    let dropped = events.iter().find_map(|event| match event {
        Event::PositionLevelsRemoved { trail_bps, reason, .. } => Some((*trail_bps, *reason)),
        _ => None,
    });
    assert_eq!(dropped, Some((Some(100), engine_core::levels::LevelsRemoved::TooManyTrails)), "{events:?}");
    assert_eq!(held(&h, &a, BTC), Some(guaranteed("98000")), "the guarantee stays");
    assert_ne!(h.engine.markets()[&BTC].guaranteed_notional, Fixed::ZERO);
    assert!(h.engine.guaranteed_notional_matches());
}

/// BTC's market holding as many trails as it takes, by the count its record prices keep.
fn trails_all_taken(h: &mut crate::common::Harness) {
    let mut state = serde_json::to_value(&h.engine).expect("the engine encodes");
    state["markets"]["1"]["trail_peaks"]["held"] = engine_core::levels::MAX_TRAILS_PER_MARKET.into();
    h.engine = serde_json::from_value(state).expect("the patched state decodes");
    h.engine.restore_indexes();
}

#[test]
fn a_resting_orders_trail_that_cannot_attach_is_held_to_the_cap_of_the_guarantee_it_leaves() {
    let (mut h, a, _) = funded_with(SMALL, 1_000);
    open_with(&mut h, &a, BTC, Side::Buy, "0.5", "100000", guaranteed("98000"));
    let limit = engine_core::command::OrderKind::Limit { price: f("99000") };
    crate::common::levels::order_with(&mut h, &a, BTC, Side::Buy, "0.6", limit, false, trailing(None, Some(100)));
    trails_all_taken(&mut h);
    h.advance(61_000);
    let events = h.price(BTC, "98980");
    // The guarantee would stay over 1.1 BTC, past the cap, so the order is cancelled and nothing grows.
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::OrderCancelled { reason: engine_core::event::CancelReason::Unfillable, .. })),
        "{events:?}"
    );
    assert_eq!(h.engine.accounts()[&a.account].positions[&BTC].qty, f("0.5"));
    assert_eq!(held(&h, &a, BTC), Some(guaranteed("98000")));
    assert!(h.engine.guaranteed_notional_matches());
}

#[test]
fn a_resting_orders_trail_that_attaches_replaces_the_guarantee_the_cap_would_have_refused() {
    let (mut h, a, _) = funded_with(SMALL, 1_000);
    open_with(&mut h, &a, BTC, Side::Buy, "0.5", "100000", guaranteed("98000"));
    let limit = engine_core::command::OrderKind::Limit { price: f("99000") };
    crate::common::levels::order_with(&mut h, &a, BTC, Side::Buy, "0.6", limit, false, trailing(None, Some(100)));
    h.advance(61_000);
    let events = h.price(BTC, "98980");
    assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
    let now = held(&h, &a, BTC).expect("levels held");
    assert!(now.trail.is_some() && !now.guaranteed, "{now:?}");
    assert_eq!(h.engine.markets()[&BTC].guaranteed_notional, Fixed::ZERO);
}

#[test]
fn a_resting_orders_trail_the_record_prices_cannot_take_is_held_to_the_cap_of_the_guarantee_it_leaves() {
    let (mut h, a, _) = funded_with(SMALL, 1_000);
    open_with(&mut h, &a, BTC, Side::Buy, "0.5", "100000", guaranteed("98000"));
    let limit = engine_core::command::OrderKind::Limit { price: f("99000") };
    crate::common::levels::order_with(&mut h, &a, BTC, Side::Buy, "0.6", limit, false, trailing(None, Some(100)));
    // The longs' side keeps as many record prices as it may, all above the price the order fills at.
    let full: serde_json::Map<String, serde_json::Value> = (1..=engine_core::levels::MAX_PEAKS_PER_SIDE as u64)
        .map(|seq| {
            let price = f("99500") - engine_core::Fixed::from_raw(i128::from(seq));
            (seq.to_string(), serde_json::json!({ "price": price, "stops": 1 }))
        })
        .collect();
    let mut state = serde_json::to_value(&h.engine).expect("the engine encodes");
    state["markets"]["1"]["trail_peaks"] =
        serde_json::json!({ "highs": full, "held": engine_core::levels::MAX_PEAKS_PER_SIDE });
    h.engine = serde_json::from_value(state).expect("the patched state decodes");
    h.engine.restore_indexes();
    h.advance(61_000);
    let events = h.price(BTC, "98980");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::OrderCancelled { reason: engine_core::event::CancelReason::Unfillable, .. })),
        "{events:?}"
    );
    assert_eq!(h.engine.accounts()[&a.account].positions[&BTC].qty, f("0.5"));
    assert_eq!(held(&h, &a, BTC), Some(guaranteed("98000")));
    assert!(h.engine.guaranteed_notional_matches());
}
