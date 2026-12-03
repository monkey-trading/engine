//! A guaranteed stop while its market is shut: moved further away or removed, never set or moved nearer.

use crate::common::guaranteed::{SPEC, SPEC_SLOPE, SPEC_V102, funded, funded_at};
use crate::common::levels::{guaranteed, held, levels, open_with, refused, set, set_event};
use crate::common::{AAPL, BTC, ny};
use engine_core::command::Command;
use engine_core::event::{Event, Reject};
use engine_core::levels::PositionLevels;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;

#[test]
fn a_shut_market_takes_a_guaranteed_stop_only_further_away_or_off() {
    let (mut h, a, _) = funded();
    h.price(AAPL, "80");
    open_with(&mut h, &a, AAPL, Side::Buy, "10", "80", guaranteed("70"));
    assert_eq!(held(&h, &a, AAPL), Some(guaranteed("70")));
    // The exchange closes at 16:00; the next command shuts the market.
    h.advance_to(ny(2026, 10, 20, 17, 0));
    h.cmd(Command::Tick);
    assert!(!h.engine.markets()[&AAPL].open);
    let unavailable = |events: &[Event]| matches!(refused(events), Reject::GuaranteedStopUnavailable { .. });
    // Nearer is refused, and so is flagging an ordinary stop.
    assert!(unavailable(&set(&mut h, &a, AAPL, guaranteed("72"))));
    assert_eq!(held(&h, &a, AAPL), Some(guaranteed("70")));
    // Further away is accepted, then an ordinary stop in its place, which cannot be flagged again while shut.
    assert_eq!(set_event(&set(&mut h, &a, AAPL, guaranteed("68"))), guaranteed("68"));
    assert_eq!(set_event(&set(&mut h, &a, AAPL, levels(None, Some("68")))), levels(None, Some("68")));
    assert!(unavailable(&set(&mut h, &a, AAPL, guaranteed("68"))));
    // Removal is always accepted.
    assert_eq!(set_event(&set(&mut h, &a, AAPL, levels(None, None))), levels(None, None));
    assert_eq!(held(&h, &a, AAPL), None);
    assert!(h.engine.guaranteed_notional_matches());
}

#[test]
fn a_guaranteed_stop_moves_further_away_while_shut_only_from_one_already_guaranteed() {
    let (mut h, a, _) = funded();
    h.price(AAPL, "80");
    open_with(&mut h, &a, AAPL, Side::Buy, "10", "80", levels(None, Some("70")));
    h.advance_to(ny(2026, 10, 20, 17, 0));
    h.cmd(Command::Tick);
    // An ordinary stop cannot be flagged at its own level, nor at a further one, while shut.
    for level in ["70", "68"] {
        assert!(matches!(refused(&set(&mut h, &a, AAPL, guaranteed(level))), Reject::GuaranteedStopUnavailable { .. }));
    }
    assert_eq!(held(&h, &a, AAPL), Some(levels(None, Some("70"))));
}

#[test]
fn a_split_scales_a_guaranteed_stop_and_keeps_its_guarantee() {
    use engine_core::command::AdminCommand;
    use engine_core::corporate::{Adjustment, CorporateAction};
    let (mut h, a, _) = funded();
    h.price(AAPL, "80");
    open_with(&mut h, &a, AAPL, Side::Buy, "3", "80", guaranteed("70"));
    let split = CorporateAction {
        id: "guaranteed".into(),
        market: AAPL,
        previous_close: ny(2026, 10, 28, 16, 0),
        ex_open: ny(2026, 10, 29, 9, 30),
        adjustment: Adjustment::Split { new_units: 3, old_units: 4 },
    };
    assert!(h.operate(AdminCommand::ScheduleCorporateAction(split)).contains(&Event::AdminApplied));
    h.advance_to(ny(2026, 10, 29, 9, 30));
    h.price(AAPL, "106.666666667");
    // The stop scales by 4/3, rounded down as a sell stop is, and stays guaranteed over the 2.25 left.
    assert_eq!(held(&h, &a, AAPL), Some(guaranteed("93.333333333")));
    assert_eq!(h.engine.accounts()[&a.account].positions[&AAPL].qty, crate::common::f("2.25"));
    assert!(h.engine.guaranteed_notional_matches());
}

#[test]
fn a_take_profit_beside_a_guaranteed_stop_moving_further_is_measured_while_shut() {
    let (mut h, a, _) = funded();
    h.price(AAPL, "80");
    open_with(&mut h, &a, AAPL, Side::Buy, "10", "80", guaranteed("70"));
    h.advance_to(ny(2026, 10, 20, 17, 0));
    h.cmd(Command::Tick);
    let with =
        |take_profit: &str| PositionLevels { take_profit: Some(crate::common::f(take_profit)), ..guaranteed("68") };
    // A take profit inside the ordinary distance of the last mark refuses the whole request; a far one applies
    // beside the stop's move.
    assert!(matches!(refused(&set(&mut h, &a, AAPL, with("80.05"))), Reject::LevelTooClose { .. }));
    assert_eq!(held(&h, &a, AAPL), Some(guaranteed("70")));
    assert_eq!(set_event(&set(&mut h, &a, AAPL, with("90"))), with("90"));
    assert!(h.engine.guaranteed_notional_matches());
}

#[test]
fn a_shut_market_takes_a_guaranteed_stop_further_away_only_within_the_maximum_distance_of_its_last_mark() {
    let (mut h, a, _) = funded_at(ProtocolVersion::V102, SPEC_V102, 1_000);
    h.price(AAPL, "80");
    open_with(&mut h, &a, AAPL, Side::Buy, "10", "80", guaranteed("76"));
    h.advance_to(ny(2026, 10, 20, 17, 0));
    h.cmd(Command::Tick);
    assert!(!h.engine.markets()[&AAPL].open);
    // The spec's maximum is 1,000 bp: 70 is 12.5% below the last mark, 74 is 7.5% below it.
    let events = set(&mut h, &a, AAPL, guaranteed("70"));
    assert!(matches!(refused(&events), Reject::GuaranteedStopTooFar { max_distance_bps: 1_000, .. }), "{events:?}");
    assert_eq!(held(&h, &a, AAPL), Some(guaranteed("76")));
    assert_eq!(set_event(&set(&mut h, &a, AAPL, guaranteed("74"))), guaranteed("74"));
}

#[test]
fn an_unpriced_open_market_takes_no_guaranteed_stop_move_where_the_spec_names_a_maximum_distance() {
    let move_further = |spec| {
        let (mut h, a, _) = funded_at(ProtocolVersion::V102, spec, 1_000);
        open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", guaranteed("98000"));
        // The quotes go stale: BTC is open with no price, and no mark stands in for one.
        h.advance(5_000);
        (set(&mut h, &a, BTC, guaranteed("97000")), held(&h, &a, BTC))
    };
    let (events, kept) = move_further(SPEC_V102);
    assert!(matches!(refused(&events), Reject::GuaranteedStopUnavailable { .. }), "{events:?}");
    assert_eq!(kept, Some(guaranteed("98000")));
    // A spec with no maximum keeps the rule from before: further away is accepted.
    let (events, kept) = move_further(SPEC);
    assert_eq!(set_event(&events), guaranteed("97000"));
    assert_eq!(kept, Some(guaranteed("97000")));
}

#[test]
fn a_split_keeps_the_rate_a_guaranteed_stop_was_set_at() {
    use engine_core::command::AdminCommand;
    use engine_core::corporate::{Adjustment, CorporateAction};
    let (mut h, a, _) = funded_at(ProtocolVersion::V102, SPEC_SLOPE, 1_000);
    h.price(AAPL, "80");
    open_with(&mut h, &a, AAPL, Side::Buy, "3", "80", guaranteed("74"));
    let rate = h.engine.accounts()[&a.account].levels[&AAPL].premium_tenth_bps;
    assert!(rate.is_some_and(|rate| rate > SPEC_SLOPE.premium_tenth_bps), "{rate:?}");
    let split = CorporateAction {
        id: "rate".into(),
        market: AAPL,
        previous_close: ny(2026, 10, 28, 16, 0),
        ex_open: ny(2026, 10, 29, 9, 30),
        adjustment: Adjustment::Split { new_units: 3, old_units: 4 },
    };
    assert!(h.operate(AdminCommand::ScheduleCorporateAction(split)).contains(&Event::AdminApplied));
    h.advance_to(ny(2026, 10, 29, 9, 30));
    h.price(AAPL, "106.666666667");
    assert_eq!(h.engine.accounts()[&a.account].levels[&AAPL].premium_tenth_bps, rate);
}
