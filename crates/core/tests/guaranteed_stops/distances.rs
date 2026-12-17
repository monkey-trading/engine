//! From `V102` a guaranteed stop lies at most its market's maximum distance from the closing price, and the
//! minimum distance widens at stress levels 1 and 2 by the spec's multiples, in place of the stress table's.

use crate::common::guaranteed::{SPEC, SPEC_SLOPE, SPEC_V102, funded_at};
use crate::common::levels::{closing_price, guaranteed, held, levels, open_with, refused, set, set_event};
use crate::common::{BTC, Client, Harness, f};
use engine_core::Fixed;
use engine_core::command::AdminCommand;
use engine_core::event::{Event, Reject};
use engine_core::fixed::Rounding;

use engine_core::guaranteed_stop::GuaranteedStopSpec;
use engine_core::levels::PositionLevels;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;

/// The harness at `V102` with BTC offering `spec`, and client 1 holding 1 BTC with no levels.
fn long_btc(spec: GuaranteedStopSpec) -> (Harness, Client) {
    let (mut h, a, _) = funded_at(ProtocolVersion::V102, spec, 1_000);
    open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", levels(None, None));
    (h, a)
}

/// A guaranteed stop `bps` of `reference` below it, as a distance rounds for a stop.
pub(super) fn below(reference: Fixed, bps: i64) -> PositionLevels {
    let level = reference - reference.mul_bps_rounded(bps, Rounding::Up);
    PositionLevels {
        take_profit: None,
        stop_loss: Some(level),
        trail: None,
        guaranteed: true,
        premium_tenth_bps: None,
        sequence: None,
    }
}

fn too_far(level: Fixed, max_distance_bps: i64, reference: Fixed) -> Reject {
    Reject::GuaranteedStopTooFar { level, max_distance_bps, reference }
}

fn too_close(level: Fixed, min_distance_bps: i64, reference: Fixed) -> Reject {
    Reject::GuaranteedStopTooClose { level, min_distance_bps, reference }
}

/// The index that takes BTC to stress `level` by a fast move up from 100000: the harness's levels 1 to 3 trigger on
/// a move of 2%, 5% and 9% within a minute.
const STRESSED_MID: [&str; 4] = ["100000", "102500", "106000", "110000"];

/// The harness at `V102` with BTC at stress `level`, which its index reached before client 1 bought 1 BTC at it.
fn long_btc_at(spec: GuaranteedStopSpec, level: usize) -> (Harness, Client) {
    let (mut h, a, _) = funded_at(ProtocolVersion::V102, spec, 1_000);
    h.price(BTC, STRESSED_MID[level]);
    assert_eq!(h.engine.markets()[&BTC].stress.level, level);
    open_with(&mut h, &a, BTC, Side::Buy, "1", STRESSED_MID[level], levels(None, None));
    assert_eq!(h.engine.accounts()[&a.account].positions[&BTC].qty, f("1"));
    (h, a)
}

pub(super) fn accepted(events: &[Event]) -> bool {
    events.iter().any(|e| matches!(e, Event::OrderAccepted { .. }))
}

pub(super) fn not_refused(events: &[Event]) -> bool {
    !events.iter().any(|e| matches!(e, Event::OrderRejected { .. }))
}

#[test]
fn an_order_names_a_guaranteed_stop_no_further_than_the_maximum_distance_on_either_side() {
    let (mut h, a, _) = funded_at(ProtocolVersion::V102, SPEC_V102, 1_000);
    // A long closes at 99990, and 1,000 bp of it is 9,999: the furthest stop is 89991.
    let events = open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", guaranteed("89990"));
    assert_eq!(refused(&events), &too_far(f("89990"), 1_000, f("99990")), "{events:?}");
    assert!(h.engine.accounts()[&a.account].positions.is_empty());
    let events = open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", guaranteed("89991"));
    assert!(accepted(&events), "{events:?}");
    assert_eq!(held(&h, &a, BTC), Some(guaranteed("89991")));
    // A short closes at 100010: the furthest stop is 110011.
    let (mut h, a, _) = funded_at(ProtocolVersion::V102, SPEC_V102, 1_000);
    let events = open_with(&mut h, &a, BTC, Side::Sell, "1", "100000", guaranteed("110012"));
    assert_eq!(refused(&events), &too_far(f("110012"), 1_000, f("100010")), "{events:?}");
    let events = open_with(&mut h, &a, BTC, Side::Sell, "1", "100000", guaranteed("110011"));
    assert!(accepted(&events), "{events:?}");
}

#[test]
fn a_levels_request_sets_or_moves_a_guaranteed_stop_no_further_than_the_maximum_distance() {
    let (mut h, a) = long_btc(SPEC_V102);
    let reference = closing_price(&h, &a, BTC);
    let far = below(reference, 1_001);
    let events = set(&mut h, &a, BTC, far);
    assert_eq!(refused(&events), &too_far(far.stop_loss.unwrap(), 1_000, reference), "{events:?}");
    assert_eq!(held(&h, &a, BTC), None);
    let edge = below(reference, 1_000);
    assert_eq!(set_event(&set(&mut h, &a, BTC, edge)), edge);
    // Moving a guaranteed stop from within the maximum to beyond it is refused as setting one is, and the stop
    // stays; sending the stop it holds again changes nothing.
    let events = set(&mut h, &a, BTC, far);
    assert!(matches!(refused(&events), Reject::GuaranteedStopTooFar { .. }), "{events:?}");
    assert_eq!(held(&h, &a, BTC), Some(edge));
    assert!(not_refused(&set(&mut h, &a, BTC, edge)));
    // An ordinary stop is not held to the maximum: only the guarantee is.
    let ordinary = PositionLevels { guaranteed: false, ..far };
    assert_eq!(set_event(&set(&mut h, &a, BTC, ordinary)), ordinary);
}

#[test]
fn a_market_whose_minimum_and_maximum_distances_are_equal_offers_a_stop_at_that_distance_only() {
    // At an index whose 100 bp is not a whole number of units, so the two distances round alike or the stop at
    // exactly that distance is refused one way or the other.
    let (mut h, a, _) =
        funded_at(ProtocolVersion::V102, GuaranteedStopSpec { max_distance_bps: Some(100), ..SPEC }, 1_000);
    h.price(BTC, "100003.3777");
    open_with(&mut h, &a, BTC, Side::Buy, "1", "100003.3777", levels(None, None));
    let reference = closing_price(&h, &a, BTC);
    let events = set(&mut h, &a, BTC, below(reference, 99));
    assert!(matches!(refused(&events), Reject::GuaranteedStopTooClose { min_distance_bps: 100, .. }), "{events:?}");
    let events = set(&mut h, &a, BTC, below(reference, 101));
    assert!(matches!(refused(&events), Reject::GuaranteedStopTooFar { max_distance_bps: 100, .. }), "{events:?}");
    let exact = below(reference, 100);
    assert_eq!(set_event(&set(&mut h, &a, BTC, exact)), exact);
}

#[test]
fn a_spec_naming_no_maximum_distance_offers_a_stop_at_any_distance_beyond_the_minimum() {
    let (mut h, a) = long_btc(SPEC);
    let reference = closing_price(&h, &a, BTC);
    let far = below(reference, 9_000);
    assert_eq!(set_event(&set(&mut h, &a, BTC, far)), far);
}

#[test]
fn the_minimum_distance_at_stress_levels_one_and_two_is_the_specs_multiple_of_it() {
    // Level 0 is the minimum distance, 100 bp; the spec's multiples are 3 and 5 against the table's 2.
    for (level, multiple_bps) in [(0, 100), (1, 300), (2, 500)] {
        let (mut h, a) = long_btc_at(SPEC_V102, level);
        let reference = closing_price(&h, &a, BTC);
        let near = below(reference, multiple_bps - 1);
        let events = set(&mut h, &a, BTC, near);
        assert_eq!(refused(&events), &too_close(near.stop_loss.unwrap(), multiple_bps, reference), "level {level}");
        let edge = below(reference, multiple_bps);
        assert_eq!(set_event(&set(&mut h, &a, BTC, edge)), edge, "level {level}");
    }
}

#[test]
fn a_stress_level_above_two_takes_the_level_two_multiple() {
    let (mut h, a) = long_btc_at(SPEC_V102, 3);
    let reference = closing_price(&h, &a, BTC);
    let near = below(reference, 499);
    let events = set(&mut h, &a, BTC, near);
    assert_eq!(refused(&events), &too_close(near.stop_loss.unwrap(), 500, reference), "{events:?}");
    let edge = below(reference, 500);
    assert_eq!(set_event(&set(&mut h, &a, BTC, edge)), edge);
}

#[test]
fn a_spec_naming_no_stress_multiples_widens_by_the_stress_tables_multiples() {
    for (level, multiple_bps) in [(1, 200), (2, 200)] {
        let (mut h, a) = long_btc_at(GuaranteedStopSpec { max_distance_bps: Some(1_000), ..SPEC }, level);
        let reference = closing_price(&h, &a, BTC);
        let events = set(&mut h, &a, BTC, below(reference, multiple_bps - 1));
        assert!(
            matches!(refused(&events), Reject::GuaranteedStopTooClose { min_distance_bps, .. } if *min_distance_bps == multiple_bps),
            "level {level}: {events:?}"
        );
    }
}

#[test]
fn a_stop_set_before_a_stress_level_rose_keeps_working_and_fires_at_its_level() {
    let (mut h, a) = long_btc(SPEC_V102);
    let reference = closing_price(&h, &a, BTC);
    let held_stop = below(reference, 200);
    assert_eq!(set_event(&set(&mut h, &a, BTC, held_stop)), held_stop);
    // The operator's floor takes BTC to level 1, whose minimum distance is 300 bp: the stop 200 bp from the
    // closing price is inside it. A fresh request that near is refused; the stop held is not checked again.
    assert!(h.operate(AdminCommand::SetStressFloor { market: Some(BTC), level: 1 }).contains(&Event::AdminApplied));
    assert_eq!(h.engine.markets()[&BTC].stress.level, 1);
    let nearer = below(closing_price(&h, &a, BTC), 200);
    let fresh = set(&mut h, &a, BTC, PositionLevels { guaranteed: true, ..nearer });
    assert!(matches!(refused(&fresh), Reject::GuaranteedStopTooClose { min_distance_bps: 300, .. }), "{fresh:?}");
    assert_eq!(held(&h, &a, BTC), Some(held_stop));
    assert!(not_refused(&set(&mut h, &a, BTC, held_stop)));
    h.advance(60_001);
    let events = h.price(BTC, "90000");
    let filled = events.iter().find_map(|e| if let Event::GuaranteedStopFilled(fill) = e { Some(fill) } else { None });
    assert_eq!(filled.map(|fill| fill.level), held_stop.stop_loss, "{events:?}");
}

#[test]
fn a_stop_set_before_a_notice_moves_the_distances_is_not_checked_against_them() {
    let (mut h, a) = long_btc(SPEC_V102);
    let reference = closing_price(&h, &a, BTC);
    let held_stop = below(reference, 150);
    assert_eq!(set_event(&set(&mut h, &a, BTC, held_stop)), held_stop);
    // The market's spec now names a 200 bp minimum distance and a 2,000 bp maximum: the stop 150 bp away is
    // inside the new minimum, a fresh one that near is refused, and the stop held is not checked again.
    let moved = GuaranteedStopSpec { min_distance_bps: 200, max_distance_bps: Some(2_000), ..SPEC_V102 };
    super::bounds::relist_by_notice(&mut h, BTC, "100000", moved);
    assert!(not_refused(&set(&mut h, &a, BTC, held_stop)));
    assert_eq!(held(&h, &a, BTC), Some(held_stop));
    let (mut h2, b, _) = funded_at(ProtocolVersion::V102, SPEC_V102, 1_000);
    open_with(&mut h2, &b, BTC, Side::Buy, "1", "100000", levels(None, None));
    super::bounds::relist_by_notice(&mut h2, BTC, "100000", moved);
    let near = below(closing_price(&h2, &b, BTC), 150);
    let fresh = set(&mut h2, &b, BTC, near);
    assert!(matches!(refused(&fresh), Reject::GuaranteedStopTooClose { min_distance_bps: 200, .. }), "{fresh:?}");
}

#[test]
fn a_stop_set_under_a_looser_maximum_stays_when_a_notice_tightens_it_and_a_new_one_that_far_is_refused() {
    for side in [Side::Buy, Side::Sell] {
        let (mut h, a, _) = funded_at(ProtocolVersion::V102, SPEC_V102, 1_000);
        open_with(&mut h, &a, BTC, side, "1", "100000", levels(None, None));
        let reference = closing_price(&h, &a, BTC);
        let beyond = |bps: i64| {
            let reach = reference.mul_bps_rounded(bps, Rounding::Up);
            let level = if side == Side::Buy { reference - reach } else { reference + reach };
            PositionLevels {
                take_profit: None,
                stop_loss: Some(level),
                trail: None,
                guaranteed: true,
                premium_tenth_bps: None,
                sequence: None,
            }
        };
        // The maximum goes to 2,000 bp by notice, and a stop is set 1,500 bp away; a second notice takes it back.
        let looser = GuaranteedStopSpec { max_distance_bps: Some(2_000), ..SPEC_V102 };
        super::bounds::relist_by_notice(&mut h, BTC, "100000", looser);
        let held_stop = beyond(1_500);
        assert_eq!(set_event(&set(&mut h, &a, BTC, held_stop)), held_stop, "{side:?}");
        super::bounds::relist_by_notice(&mut h, BTC, "100000", SPEC_V102);
        assert_eq!(h.engine.markets()[&BTC].spec.guaranteed_stop, Some(SPEC_V102));
        // The stop held is not measured against the tighter maximum; a request moving to another level that far is.
        assert!(not_refused(&set(&mut h, &a, BTC, held_stop)), "{side:?}");
        assert_eq!(held(&h, &a, BTC), Some(held_stop));
        let other = beyond(1_600);
        let events = set(&mut h, &a, BTC, other);
        assert!(
            matches!(refused(&events), Reject::GuaranteedStopTooFar { max_distance_bps: 1_000, .. }),
            "{side:?} {events:?}"
        );
    }
}

#[test]
fn the_maximum_distance_widens_with_the_stress_level_as_the_minimum_does() {
    // The spec's maximum is 1,000 bp and its multiples are 3 and 5: 3,000 bp at level 1 and 5,000 bp at level 2.
    for (level, maximum_bps) in [(0, 1_000), (1, 3_000), (2, 5_000)] {
        let (mut h, a) = long_btc_at(SPEC_V102, level);
        let reference = closing_price(&h, &a, BTC);
        let far = below(reference, maximum_bps + 1);
        let events = set(&mut h, &a, BTC, far);
        assert_eq!(refused(&events), &too_far(far.stop_loss.unwrap(), maximum_bps, reference), "level {level}");
        let edge = below(reference, maximum_bps);
        assert_eq!(set_event(&set(&mut h, &a, BTC, edge)), edge, "level {level}");
    }
}

#[test]
fn a_premium_slope_raises_the_rate_with_the_stops_distance_beyond_the_minimum() {
    let (mut h, a) = long_btc(SPEC_SLOPE);
    let reference = closing_price(&h, &a, BTC);
    // 2 bp of premium at the 100 bp minimum, and 0.2 bp more for each bp beyond it: 42 tenths at 300 bp.
    for (bps, rate) in [(100, 20), (101, 22), (300, 420), (1_000, 1_820)] {
        let stop = below(reference, bps);
        set(&mut h, &a, BTC, stop);
        let held_rate = h.engine.accounts()[&a.account].levels[&BTC].premium_tenth_bps;
        assert_eq!(held_rate, Some(rate), "{bps} bp");
        let level = stop.stop_loss.unwrap();
        let held_premium = h.engine.guaranteed_premiums(&h.engine.accounts()[&a.account])[&BTC];
        let expected = f("1").mul_rounded(level, Rounding::Up).mul_tenth_bps_rounded(rate, Rounding::Up);
        assert_eq!(held_premium, expected, "{bps} bp");
    }
}

#[test]
fn a_stop_pays_the_rate_it_was_set_at_whatever_the_spec_says_when_it_fires() {
    let (mut h, a) = long_btc(SPEC_SLOPE);
    let reference = closing_price(&h, &a, BTC);
    let stop = below(reference, 300);
    set(&mut h, &a, BTC, stop);
    // A notice moves the slope to twice its launch value and the base rate to 3 bp; the stop keeps its rate.
    let moved = GuaranteedStopSpec { premium_slope_milli: Some(4_000), premium_tenth_bps: 30, ..SPEC_SLOPE };
    super::bounds::relist_by_notice(&mut h, BTC, "100000", moved);
    assert_eq!(h.engine.accounts()[&a.account].levels[&BTC].premium_tenth_bps, Some(420));
    let balance = h.engine.accounts()[&a.account].balance;
    h.advance(60_001);
    let events = h.price(BTC, "90000");
    let fill = events.iter().find_map(|e| if let Event::GuaranteedStopFilled(f) = e { Some(f) } else { None });
    let level = stop.stop_loss.unwrap();
    let expected = f("1").mul_rounded(level, Rounding::Up).mul_tenth_bps_rounded(420, Rounding::Up);
    assert_eq!(fill.map(|fill| fill.premium), Some(expected), "{events:?}");
    assert!(h.engine.accounts()[&a.account].balance < balance);
}

#[test]
fn the_slope_is_measured_beyond_the_minimum_distance_at_the_stress_level_the_stop_is_set_at() {
    // At level 1 the minimum is 300 bp: a stop 400 bp away is 100 bp beyond it, 0.2 bp of premium each.
    let (mut h, a) = long_btc_at(SPEC_SLOPE, 1);
    let reference = closing_price(&h, &a, BTC);
    set(&mut h, &a, BTC, below(reference, 400));
    assert_eq!(h.engine.accounts()[&a.account].levels[&BTC].premium_tenth_bps, Some(20 + 200));
}

#[test]
fn a_spec_with_no_slope_records_no_rate_and_charges_its_own() {
    let (mut h, a) = long_btc(SPEC_V102);
    let reference = closing_price(&h, &a, BTC);
    set(&mut h, &a, BTC, below(reference, 500));
    assert_eq!(h.engine.accounts()[&a.account].levels[&BTC].premium_tenth_bps, None);
}

#[test]
fn a_rate_is_never_more_than_ten_percent_of_notional() {
    let spec = GuaranteedStopSpec { premium_slope_milli: Some(1_000_000), max_distance_bps: Some(9_000), ..SPEC_V102 };
    let (mut h, a) = long_btc(spec);
    let reference = closing_price(&h, &a, BTC);
    set(&mut h, &a, BTC, below(reference, 5_000));
    assert_eq!(h.engine.accounts()[&a.account].levels[&BTC].premium_tenth_bps, Some(10_000));
}

/// 9.4 BTC at 10% margin leave almost all of $100k's cash committed, so a premium at the ceiling cannot be held back
/// while one at the base rate can.
const STEEP: GuaranteedStopSpec = GuaranteedStopSpec { premium_slope_milli: Some(1_000_000), ..SPEC_V102 };

pub(super) fn is_insufficient_margin(events: &[Event]) -> bool {
    matches!(refused(events), Reject::InsufficientMargin { .. })
}

#[test]
fn a_levels_request_holds_back_the_premium_at_the_rate_the_stop_would_be_set_at() {
    for (spec, refused_for_margin) in [(STEEP, true), (SPEC_V102, false)] {
        let (mut h, a, _) = funded_at(ProtocolVersion::V102, spec, 1_000);
        open_with(&mut h, &a, BTC, Side::Buy, "9.4", "100000", levels(None, None));
        let reference = closing_price(&h, &a, BTC);
        let events = set(&mut h, &a, BTC, below(reference, 300));
        if refused_for_margin {
            assert!(is_insufficient_margin(&events), "{events:?}");
            assert_eq!(held(&h, &a, BTC), None);
        } else {
            assert!(not_refused(&events), "{events:?}");
        }
    }
}

#[test]
fn an_order_naming_a_stop_holds_back_the_premium_at_the_rate_it_would_be_set_at() {
    for (spec, refused_for_margin) in [(STEEP, true), (SPEC_V102, false)] {
        let (mut h, a, _) = funded_at(ProtocolVersion::V102, spec, 1_000);
        let events = open_with(&mut h, &a, BTC, Side::Buy, "9.4", "100000", guaranteed("96900"));
        if refused_for_margin {
            assert!(is_insufficient_margin(&events), "{events:?}");
            assert!(h.engine.accounts()[&a.account].positions.is_empty());
        } else {
            assert!(accepted(&events), "{events:?}");
        }
    }
}
