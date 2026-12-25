//! Guaranteed stops from `V97`, through `Engine::apply`: a stop loss flagged guaranteed fills at its level
//! when its closing price reaches it, gap included, for a premium taken then; its premium is held back
//! from free margin while it is set. The caps, the listing bounds, the shut-market rules and the split are
//! in `guaranteed_stops/`.

#[path = "guaranteed_stops/bounds.rs"]
mod bounds;
#[path = "guaranteed_stops/caps.rs"]
mod caps;
mod common;
#[path = "guaranteed_stops/discount.rs"]
mod discount;
#[path = "guaranteed_stops/distances.rs"]
mod distances;
#[path = "guaranteed_stops/grid.rs"]
mod grid;
#[path = "guaranteed_stops/held_rate.rs"]
mod held_rate;
#[path = "guaranteed_stops/shut.rs"]
mod shut;
#[path = "guaranteed_stops/trail.rs"]
mod trail;

use common::close_spread::trade;
use common::events::only_fill;
use common::guaranteed::{SPEC, funded, funded_with, premium};
use common::levels::{
    closing_price, guaranteed, held, levels, open_with, order_with, refused, removed, set, set_event,
};
use common::{BTC, ETH, f};
use engine_core::Fixed;
use engine_core::command::OrderKind;
use engine_core::event::{Event, GuaranteedStopFill, Reject};
use engine_core::guaranteed_stop::GuaranteedStopSpec;
use engine_core::levels::{LevelKind, LevelsRemoved};
use engine_core::types::Side;

/// The harness's trailing window for fast moves: a price past it leaves BTC at stress level 0.
const MOVE_WINDOW_MS: i64 = 60_000;

/// BTC priced at `mid` once the fast-move window has passed since the last price.
fn past_the_move_window(h: &mut common::Harness, mid: &str) -> Vec<Event> {
    h.advance(MOVE_WINDOW_MS + 1);
    h.price(BTC, mid)
}

fn filled(events: &[Event]) -> &Event {
    events.iter().find(|e| matches!(e, Event::GuaranteedStopFilled(_))).unwrap_or_else(|| panic!("{events:?}"))
}

fn initial_margin(h: &common::Harness, a: &common::Client) -> Fixed {
    h.engine.margin_standing(a.account).expect("credited").initial_margin
}

#[test]
fn an_order_names_a_guaranteed_stop_its_position_takes() {
    let (mut h, a, _) = funded();
    let events = open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", guaranteed("98000"));
    assert!(events.iter().any(|e| matches!(e, Event::OrderAccepted { .. })), "{events:?}");
    assert_eq!(set_event(&events), guaranteed("98000"));
    assert_eq!(held(&h, &a, BTC), Some(guaranteed("98000")));
    // A later order that names no level leaves the guarantee, and it covers the bigger position.
    only_fill(&trade(&mut h, &a, BTC, Side::Buy, "1", "100000"));
    assert_eq!(held(&h, &a, BTC), Some(guaranteed("98000")));
    assert!(h.engine.guaranteed_notional_matches());
}

#[test]
fn a_guaranteed_stop_fills_at_its_level_through_a_gap_and_pays_its_premium() {
    let (mut h, a, b) = funded();
    common::batch::onboard(&mut h, &b, "100000");
    open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", guaranteed("98000"));
    open_with(&mut h, &b, BTC, Side::Buy, "1", "100000", levels(None, Some("98000")));
    let (balance_a, balance_b) = (h.engine.accounts()[&a.account].balance, h.engine.accounts()[&b.account].balance);
    let events = past_the_move_window(&mut h, "90000");
    // The ordinary stop closes at the closing price; the guaranteed one at its level, with no spread.
    let fills = common::events::fills(&events);
    let [fill_a, fill_b] = fills[..] else { panic!("{events:?}") };
    assert_eq!((fill_a.account, fill_a.price, fill_a.spread_bps, fill_a.position), (a.account, f("98000"), 0, f("0")));
    assert_eq!((fill_b.account, fill_b.price), (b.account, f("89991")));
    let level_premium = premium("1", "98000");
    assert_eq!(level_premium, f("19.6"));
    let Event::GuaranteedStopFilled(GuaranteedStopFill {
        level,
        closing_price,
        shortfall,
        premium: charged,
        order_id,
        ..
    }) = filled(&events)
    else {
        unreachable!()
    };
    assert_eq!((*level, *closing_price, *shortfall, *charged), (f("98000"), f("89991"), f("8009"), level_premium));
    assert_eq!(*order_id, fill_a.order_id);
    // The premium comes off A's balance beside its loss; B pays none.
    assert_eq!(h.engine.accounts()[&a.account].balance, balance_a + fill_a.realised_pnl - level_premium);
    assert_eq!(h.engine.accounts()[&b.account].balance, balance_b + fill_b.realised_pnl);
    assert_eq!(removed_by(&events, a.account), LevelsRemoved::StopLoss);
    assert_eq!(held(&h, &a, BTC), None);
    assert_eq!(h.engine.markets()[&BTC].guaranteed_notional, Fixed::ZERO);
    h.assert_conserved(Fixed::ZERO);
    // The guaranteed stop fires in its round before the price's ordinary stops, one a unit.
    common::micro::replay_both_ways(&h.log);
}

fn removed_by(events: &[Event], account: engine_core::types::AccountId) -> LevelsRemoved {
    events
        .iter()
        .find_map(|e| match e {
            Event::PositionLevelsRemoved { account: a, reason, .. } if *a == account => Some(*reason),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{events:?}"))
}

#[test]
fn a_guaranteed_stop_the_closing_price_does_not_reach_fills_nothing_and_charges_nothing() {
    let (mut h, a, _) = funded();
    open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", guaranteed("98000"));
    let balance = h.engine.accounts()[&a.account].balance;
    let events = past_the_move_window(&mut h, "98500");
    assert!(!events.iter().any(|e| matches!(e, Event::GuaranteedStopFilled(_) | Event::Fill(_))), "{events:?}");
    assert_eq!(h.engine.accounts()[&a.account].balance, balance);
    // Removed, it never charges.
    let events = set(&mut h, &a, BTC, levels(None, None));
    assert_eq!(set_event(&events), levels(None, None));
    assert_eq!(h.engine.accounts()[&a.account].balance, balance);
    assert!(h.engine.guaranteed_notional_matches());
}

#[test]
fn a_guaranteed_stops_premium_is_held_back_until_it_fires_or_goes() {
    let (mut h, a, _) = funded();
    open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", levels(None, Some("98000")));
    let (initial, withdrawable, maintenance) = {
        let standing = h.engine.margin_standing(a.account).unwrap();
        (standing.initial_margin, standing.withdrawable, standing.maintenance_margin)
    };
    // Flagging the stop guaranteed holds its premium back from the initial requirement and the free cash.
    let events = set(&mut h, &a, BTC, guaranteed("98000"));
    assert_eq!(set_event(&events), guaranteed("98000"));
    let standing = h.engine.margin_standing(a.account).unwrap();
    assert_eq!(standing.initial_margin, initial + premium("1", "98000"));
    // The close-out level reads none of it.
    assert_eq!(standing.maintenance_margin, maintenance);
    assert_eq!(standing.withdrawable, withdrawable - premium("1", "98000"));
    // A smaller position holds less back; removing the flag, or the position, holds none.
    only_fill(&common::close_spread::reduce(&mut h, &a, BTC, Side::Sell, "0.5", "100000"));
    assert!(initial_margin(&h, &a) < initial + premium("1", "98000"));
    set(&mut h, &a, BTC, levels(None, Some("98000")));
    let released = initial_margin(&h, &a);
    only_fill(&common::close_spread::reduce(&mut h, &a, BTC, Side::Sell, "0.5", "100000"));
    assert_eq!(held(&h, &a, BTC), None);
    assert!(released > initial_margin(&h, &a));
    assert!(h.engine.guaranteed_notional_matches());
}

#[test]
fn a_stop_that_would_leave_equity_below_the_requirement_with_its_premium_is_refused() {
    let spec = GuaranteedStopSpec { premium_tenth_bps: 5_000, ..SPEC };
    let (mut h, a, _) = funded_with(spec, 1_000);
    // 9.4 BTC at 10% margin leaves little free; a 5% premium on it is far more.
    open_with(&mut h, &a, BTC, Side::Buy, "9.4", "100000", levels(None, Some("98000")));
    let events = set(&mut h, &a, BTC, guaranteed("98000"));
    assert!(matches!(refused(&events), Reject::InsufficientMargin { .. }), "{events:?}");
    assert_eq!(held(&h, &a, BTC), Some(levels(None, Some("98000"))));
    // The same order naming it is refused too, and nothing fills.
    let events = open_with(&mut h, &a, BTC, Side::Buy, "0.3", "100000", guaranteed("98000"));
    assert!(matches!(refused(&events), Reject::InsufficientMargin { .. }), "{events:?}");
}

#[test]
fn a_guaranteed_stop_is_refused_where_the_rules_offer_none() {
    let (mut h, a, _) = funded();
    h.price(ETH, "4000");
    // ETH names no spec.
    let events = open_with(&mut h, &a, ETH, Side::Buy, "1", "4000", guaranteed("3800"));
    assert!(matches!(refused(&events), Reject::GuaranteedStopUnavailable { .. }), "{events:?}");
    // Only a market order carries one.
    let limit = OrderKind::Limit { price: f("99000") };
    let events = order_with(&mut h, &a, BTC, Side::Buy, "1", limit, false, guaranteed("97000"));
    assert!(matches!(refused(&events), Reject::GuaranteedStopUnavailable { .. }), "{events:?}");
    // A flag with no stop loss names nothing to guarantee.
    let none = engine_core::levels::PositionLevels {
        take_profit: None,
        stop_loss: None,
        trail: None,
        guaranteed: true,
        premium_tenth_bps: None,
        sequence: None,
    };
    let events = open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", none);
    assert!(matches!(refused(&events), Reject::GuaranteedStopUnavailable { .. }), "{events:?}");
    let flagged = engine_core::levels::PositionLevels {
        take_profit: Some(f("102000")),
        stop_loss: None,
        trail: None,
        guaranteed: true,
        premium_tenth_bps: None,
        sequence: None,
    };
    let events = open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", flagged);
    assert!(matches!(refused(&events), Reject::GuaranteedStopUnavailable { .. }), "{events:?}");
    assert!(h.engine.accounts()[&a.account].positions.is_empty());
}

#[test]
fn a_guaranteed_stop_inside_the_minimum_distance_is_refused_and_a_stress_level_widens_it() {
    let (mut h, a, _) = funded();
    // BTC's guaranteed distance is 100 bp of its 99990 closing price.
    let reference = f("99990");
    let too_close =
        |level: &str, bps| Reject::GuaranteedStopTooClose { level: f(level), min_distance_bps: bps, reference };
    let events = open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", guaranteed("99200"));
    assert_eq!(refused(&events), &too_close("99200", 100));
    let events = open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", guaranteed("98900"));
    assert!(events.iter().any(|e| matches!(e, Event::OrderAccepted { .. })), "{events:?}");
    set(&mut h, &a, BTC, levels(None, None));
    // At stress level 1, whose size multiplier is 2x, it is 200 bp: 98900 is now too close.
    let applied = h.operate(engine_core::command::AdminCommand::SetStressFloor { market: Some(BTC), level: 1 });
    assert!(applied.contains(&Event::AdminApplied), "{applied:?}");
    let closing = closing_price(&h, &a, BTC);
    let events = set(&mut h, &a, BTC, guaranteed("98900"));
    assert!(
        matches!(refused(&events), Reject::GuaranteedStopTooClose { min_distance_bps: 200, reference, .. } if *reference == closing),
        "{events:?}"
    );
}

#[test]
fn a_reversal_removes_a_guaranteed_stop_and_its_notional() {
    let (mut h, a, _) = funded();
    open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", guaranteed("98000"));
    let events = trade(&mut h, &a, BTC, Side::Sell, "2", "100000");
    assert_eq!(removed(&events), LevelsRemoved::Reversed);
    assert_eq!(h.engine.markets()[&BTC].guaranteed_notional, Fixed::ZERO);
    assert!(h.engine.guaranteed_notional_matches());
    let kinds: Vec<_> = events
        .iter()
        .filter_map(|e| if let Event::PositionLevelTriggered { level, .. } = e { Some(*level) } else { None })
        .collect();
    assert!(!kinds.contains(&LevelKind::StopLoss));
}

#[test]
fn units_a_resting_order_buys_at_a_gap_price_never_inherit_a_guarantee_the_price_had_reached() {
    let (mut h, a, _) = funded();
    open_with(&mut h, &a, BTC, Side::Buy, "0.1", "100000", guaranteed("98000"));
    // A buy limit far below the market, which the gap fills at the gap price.
    let limit = OrderKind::Limit { price: f("90000") };
    let events = order_with(&mut h, &a, BTC, Side::Buy, "5", limit, false, levels(None, None));
    assert!(events.iter().any(|e| matches!(e, Event::OrderAccepted { .. })), "{events:?}");
    let events = past_the_move_window(&mut h, "80000");
    // The stop closes the 0.1 at its level first; the limit then buys 5 at the gap price and holds them.
    let fills = common::events::fills(&events);
    let [stopped, bought] = fills[..] else { panic!("{events:?}") };
    assert_eq!((stopped.side, stopped.qty, stopped.price), (Side::Sell, f("0.1"), f("98000")));
    assert_eq!((bought.side, bought.qty), (Side::Buy, f("5")));
    assert!(bought.price < f("90000"), "{events:?}");
    assert_eq!(held(&h, &a, BTC), None);
    assert_eq!(h.engine.accounts()[&a.account].positions[&BTC].qty, f("5"));
    assert!(h.engine.guaranteed_notional_matches());
}

#[test]
fn a_short_is_guaranteed_through_a_gap_up_and_measured_on_the_other_side() {
    let (mut h, a, _) = funded();
    let too_close = open_with(&mut h, &a, BTC, Side::Sell, "1", "100000", guaranteed("100500"));
    assert!(matches!(refused(&too_close), Reject::GuaranteedStopTooClose { .. }), "{too_close:?}");
    open_with(&mut h, &a, BTC, Side::Sell, "1", "100000", guaranteed("102000"));
    let balance = h.engine.accounts()[&a.account].balance;
    let events = past_the_move_window(&mut h, "110000");
    let fill = only_fill(&events);
    assert_eq!((fill.side, fill.price, fill.spread_bps, fill.position), (Side::Buy, f("102000"), 0, f("0")));
    let Event::GuaranteedStopFilled(stop) = filled(&events) else { unreachable!() };
    // The ordinary close would have paid 110011, 8011 more than the level.
    assert_eq!((stop.closing_price, stop.shortfall, stop.premium), (f("110011"), f("8011"), premium("1", "102000")));
    assert_eq!(h.engine.accounts()[&a.account].balance, balance + fill.realised_pnl - stop.premium);
}

#[test]
fn a_close_out_removes_a_guaranteed_stop_without_charging_its_premium() {
    let (mut h, a, _) = funded();
    open_with(&mut h, &a, BTC, Side::Buy, "9", "100000", guaranteed("90000"));
    let events = past_the_move_window(&mut h, "93000");
    assert!(events.iter().any(|e| matches!(e, Event::CloseOut { .. })), "{events:?}");
    assert!(only_fill(&events).liquidation);
    assert!(!events.iter().any(|e| matches!(e, Event::GuaranteedStopFilled(_))), "{events:?}");
    assert_eq!(removed(&events), LevelsRemoved::CloseOut);
    assert_eq!(h.engine.markets()[&BTC].guaranteed_notional, Fixed::ZERO);
}

#[test]
fn an_unpriced_open_market_takes_a_guaranteed_stop_only_further_away() {
    let (mut h, a, _) = funded();
    open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", guaranteed("98000"));
    // The quotes go stale: BTC is open with no price.
    h.advance(5_000);
    let nearer = set(&mut h, &a, BTC, guaranteed("98500"));
    assert!(matches!(refused(&nearer), Reject::GuaranteedStopUnavailable { .. }), "{nearer:?}");
    assert_eq!(set_event(&set(&mut h, &a, BTC, guaranteed("97000"))), guaranteed("97000"));
    assert!(h.engine.guaranteed_notional_matches());
}

#[test]
fn flagging_an_ordinary_stop_guaranteed_measures_it_against_the_ordinary_distance_too() {
    // A guaranteed distance of 10 bp is inside BTC's 20 bp ordinary one.
    let (mut h, a, _) = funded_with(GuaranteedStopSpec { min_distance_bps: 10, ..SPEC }, 1_000);
    open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", levels(None, Some("99780")));
    h.price(BTC, "99900");
    // The stop is 11 bp from the closing price: far enough for the guarantee, too near for any stop.
    let events = set(&mut h, &a, BTC, guaranteed("99780"));
    assert!(matches!(refused(&events), Reject::LevelTooClose { .. }), "{events:?}");
    assert_eq!(held(&h, &a, BTC), Some(levels(None, Some("99780"))));
    // An add that flags it is measured the same way, and fills nothing.
    let events = open_with(&mut h, &a, BTC, Side::Buy, "0.1", "99900", guaranteed("99780"));
    assert!(matches!(refused(&events), Reject::LevelTooClose { .. }), "{events:?}");
    assert_eq!(h.engine.accounts()[&a.account].positions[&BTC].qty, f("1"));
    assert_eq!(held(&h, &a, BTC), Some(levels(None, Some("99780"))));
}
