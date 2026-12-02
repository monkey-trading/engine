//! The caps on the worst-case shortfall of the house's guaranteed stops, per market and in total.

use crate::common::guaranteed::{SPEC, funded_with};
use crate::common::levels::{guaranteed, held, levels, open_with, refused, set};
use crate::common::{AAPL, BTC};
use engine_core::event::{Event, GuaranteedStopCapScope, Reject};
use engine_core::guaranteed_stop::GuaranteedStopSpec;
use engine_core::types::Side;

/// A cap of 0.01% of BTC's $50m house cap, $5000 of worst-case shortfall: at the 5% gap budget, $100k of
/// notional at the stops' levels.
const SMALL: GuaranteedStopSpec = GuaranteedStopSpec { cap_bps: 1, ..SPEC };

fn cap(scope: GuaranteedStopCapScope) -> Reject {
    Reject::GuaranteedStopCap { scope }
}

#[test]
fn a_market_cap_refuses_a_stop_past_it_and_a_fill_that_grows_one_past_it() {
    let (mut h, a, _) = funded_with(SMALL, 1_000);
    // 1.2 BTC at a 98000 stop is $117.6k of notional: past the cap.
    let events = open_with(&mut h, &a, BTC, Side::Buy, "1.2", "100000", guaranteed("98000"));
    assert_eq!(refused(&events), &cap(GuaranteedStopCapScope::Market));
    assert!(h.engine.accounts()[&a.account].positions.is_empty());
    // 0.5 BTC is $49k.
    open_with(&mut h, &a, BTC, Side::Buy, "0.5", "100000", guaranteed("98000"));
    assert!(held(&h, &a, BTC).is_some_and(|levels| levels.guaranteed));
    // An add that names nothing grows the guaranteed position to $107.8k, past it, and is refused.
    let events = crate::common::close_spread::trade(&mut h, &a, BTC, Side::Buy, "0.6", "100000");
    assert_eq!(refused(&events), &cap(GuaranteedStopCapScope::Market));
    // An add the cap holds goes through, and a reduction always does.
    let events = crate::common::close_spread::trade(&mut h, &a, BTC, Side::Buy, "0.4", "100000");
    assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
    assert!(h.engine.guaranteed_notional_matches());
    let events = set(&mut h, &a, BTC, guaranteed("90000"));
    assert!(events.iter().any(|e| matches!(e, Event::PositionLevelsSet { .. })), "{events:?}");
}

#[test]
fn a_stop_already_set_stays_when_the_cap_is_gone_and_flagging_a_stop_needs_room_under_it() {
    let (mut h, a, _) = funded_with(SMALL, 1_000);
    open_with(&mut h, &a, BTC, Side::Buy, "1.2", "100000", levels(None, Some("98000")));
    let events = set(&mut h, &a, BTC, guaranteed("98000"));
    assert_eq!(refused(&events), &cap(GuaranteedStopCapScope::Market));
    assert_eq!(held(&h, &a, BTC), Some(levels(None, Some("98000"))));
    // A smaller position fits.
    crate::common::close_spread::reduce(&mut h, &a, BTC, Side::Sell, "0.7", "100000");
    let events = set(&mut h, &a, BTC, guaranteed("98000"));
    assert!(events.iter().any(|e| matches!(e, Event::PositionLevelsSet { .. })), "{events:?}");
}

#[test]
fn the_total_cap_holds_every_markets_stops_together() {
    // BTC's own cap is $2.5m of shortfall; the total cap is 0.01% of the $200m total cap, $20k, which is
    // $400k of notional at the 5% budget.
    let (mut h, a, _) = funded_with(SPEC, 1);
    let events = open_with(&mut h, &a, BTC, Side::Buy, "5", "100000", guaranteed("98000"));
    assert_eq!(refused(&events), &cap(GuaranteedStopCapScope::Total));
    let events = open_with(&mut h, &a, BTC, Side::Buy, "3", "100000", guaranteed("98000"));
    assert!(events.iter().any(|e| matches!(e, Event::OrderAccepted { .. })), "{events:?}");
}

#[test]
fn with_no_total_cap_no_guaranteed_stop_is_accepted() {
    let (mut h, a, _) = funded_with(SPEC, 0);
    let events = open_with(&mut h, &a, BTC, Side::Buy, "0.1", "100000", guaranteed("98000"));
    assert_eq!(refused(&events), &cap(GuaranteedStopCapScope::Total));
}

#[test]
fn the_total_cap_adds_up_the_stops_of_every_market() {
    // $20k of worst-case shortfall in all, at each market's 5% budget: $400k of notional at the stops' levels.
    let (mut h, a, _) = funded_with(SPEC, 1);
    h.price(AAPL, "80");
    // 3 BTC at a 98000 stop is $294k, 14.7k of it; 1600 AAPL at 70 is $112k, 5.6k more, which together pass.
    open_with(&mut h, &a, BTC, Side::Buy, "3", "100000", guaranteed("98000"));
    let events = open_with(&mut h, &a, AAPL, Side::Buy, "1600", "80", guaranteed("70"));
    assert_eq!(refused(&events), &cap(GuaranteedStopCapScope::Total));
    assert!(!h.engine.accounts()[&a.account].positions.contains_key(&AAPL));
    // 1000 AAPL is $70k, 3.5k, which fits beside BTC's.
    let events = open_with(&mut h, &a, AAPL, Side::Buy, "1000", "80", guaranteed("70"));
    assert!(events.iter().any(|e| matches!(e, Event::OrderAccepted { .. })), "{events:?}");
    assert!(h.engine.guaranteed_notional_matches());
}

#[test]
fn a_resting_order_the_cap_refuses_is_cancelled_as_unfillable() {
    let (mut h, a, _) = funded_with(SMALL, 1_000);
    open_with(&mut h, &a, BTC, Side::Buy, "0.5", "100000", guaranteed("98000"));
    let limit = engine_core::command::OrderKind::Limit { price: crate::common::f("99000") };
    let events = crate::common::levels::order_with(&mut h, &a, BTC, Side::Buy, "0.6", limit, false, levels(None, None));
    assert!(events.iter().any(|e| matches!(e, Event::OrderAccepted { .. })), "{events:?}");
    // Its fill would grow the guaranteed position past the cap, so it is cancelled when the price reaches it.
    h.advance(61_000);
    let events = h.price(BTC, "98900");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::OrderCancelled { reason: engine_core::event::CancelReason::Unfillable, .. })),
        "{events:?}"
    );
    assert_eq!(h.engine.accounts()[&a.account].positions[&BTC].qty, crate::common::f("0.5"));
}

#[test]
fn a_resting_order_naming_an_ordinary_stop_replaces_the_guarantee_the_cap_would_have_refused() {
    let (mut h, a, _) = funded_with(SMALL, 1_000);
    open_with(&mut h, &a, BTC, Side::Buy, "0.5", "100000", guaranteed("98000"));
    let limit = engine_core::command::OrderKind::Limit { price: crate::common::f("99000") };
    let ordinary = levels(None, Some("97000"));
    crate::common::levels::order_with(&mut h, &a, BTC, Side::Buy, "0.6", limit, false, ordinary);
    h.advance(61_000);
    let events = h.price(BTC, "98900");
    // The fill's stop is ordinary, so the position no longer needs the cap's room and the order fills.
    assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
    assert_eq!(held(&h, &a, BTC), Some(levels(None, Some("97000"))));
    assert_eq!(h.engine.markets()[&BTC].guaranteed_notional, engine_core::Fixed::ZERO);
}
