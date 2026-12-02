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
    let events = open_with(&mut h, &a, BTC, Side::Buy, "0.5", "100000", guaranteed_trail());
    assert!(unavailable(&events), "{events:?}");
    open_with(&mut h, &a, BTC, Side::Buy, "0.5", "100000", trailing(None, None));
    let events = set(&mut h, &a, BTC, guaranteed_trail());
    assert!(unavailable(&events), "{events:?}");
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
