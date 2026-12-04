//! A knock-out's level is a guaranteed stop, so `V102`'s guaranteed-stop values apply to it: the maximum distance, the
//! spec's stress multiples of the minimum distance, and a premium rate that rises with the level's distance and is
//! recorded when the level is set, which a later add, the reserve and the fire keep.

mod common;

use common::guaranteed::SPEC;
use common::knock_out::{BEAR, BULL, funded_with};
use common::levels::{guaranteed, open_with, refused};
use common::{BTC, f};
use engine_core::command::AdminCommand;
use engine_core::event::{Event, Reject};
use engine_core::guaranteed_stop::{GuaranteedStopSpec, StressMultiples};
use engine_core::types::Side;

fn filled(events: &[Event]) -> bool {
    events.iter().any(|e| matches!(e, Event::Fill(_)))
}

#[test]
fn a_level_beyond_the_maximum_distance_is_refused_and_a_tier_floor_beyond_it_leaves_none() {
    let (mut h, a) = funded_with(GuaranteedStopSpec { max_distance_bps: Some(1_500), ..SPEC });
    let events = open_with(&mut h, &a, BULL, Side::Buy, "1", "100100", guaranteed("80000"));
    assert!(matches!(refused(&events), Reject::GuaranteedStopTooFar { max_distance_bps: 1_500, .. }), "{events:?}");
    let preview = h.engine.preview_knock_out(a.account, BULL, Side::Buy, f("1"), Some(f("80000"))).expect("credited");
    assert!(matches!(preview.refused, Some(Reject::GuaranteedStopTooFar { .. })), "{preview:?}");
    assert!(filled(&open_with(&mut h, &a, BULL, Side::Buy, "1", "100100", guaranteed("90000"))));
    // With a maximum below tier 0's 5% floor no level meets both, and the ladder declines.
    let (h, a) = funded_with(GuaranteedStopSpec { max_distance_bps: Some(400), ..SPEC });
    let quote = h.engine.quote(a.account, BULL, Side::Buy, f("1")).expect("it prices");
    assert!(matches!(quote.declined, Some(Reject::KnockOutUnavailable { .. })), "{quote:?}");
    // The account read then offers no leverage in it, in either direction.
    let read = h.engine.margin_standing(a.account).expect("credited").max_leverage;
    assert_eq!((read[&BULL], read[&BEAR]), (f("0"), f("0")), "{read:?}");
    // A minimum distance of the whole price leaves a bull no level above zero, so it offers no leverage either.
    let (h, a) = funded_with(GuaranteedStopSpec { min_distance_bps: 10_000, ..SPEC });
    let read = h.engine.margin_standing(a.account).expect("credited").max_leverage;
    assert_eq!(read[&BULL], f("0"), "{read:?}");
    // A maximum a hair under the floor refuses a bear's level the floor and the maximum, measured from the fill and
    // the closing price, would both admit apart.
    let (h, a) = funded_with(GuaranteedStopSpec { max_distance_bps: Some(499), ..SPEC });
    let preview = h.engine.preview_knock_out(a.account, BEAR, Side::Buy, f("1"), Some(f("104990"))).expect("credited");
    assert!(matches!(preview.refused, Some(Reject::KnockOutUnavailable { .. })), "{preview:?}");
}

#[test]
fn the_specs_stress_multiples_widen_a_knock_outs_minimum_distance() {
    let multiples = Some(StressMultiples { level_1_bps: 100_000, level_2_bps: 100_000 });
    let (mut h, a) = funded_with(GuaranteedStopSpec { stress_multiples: multiples, ..SPEC });
    h.operator_admin(AdminCommand::SetStressFloor { market: Some(BTC), level: 1 });
    // At stress level 1 the 1% minimum distance is ten times: a level 7% away is refused, one 11% away is not. The
    // knock-out market takes its underlying's level.
    let events = open_with(&mut h, &a, BULL, Side::Buy, "1", "100100", guaranteed("93000"));
    assert!(matches!(refused(&events), Reject::GuaranteedStopTooClose { min_distance_bps: 1_000, .. }), "{events:?}");
    assert!(filled(&open_with(&mut h, &a, BULL, Side::Buy, "1", "100100", guaranteed("89000"))));
}

#[test]
fn a_premium_that_rises_with_distance_is_recorded_with_the_level_and_paid_at_it() {
    let rising = GuaranteedStopSpec { max_distance_bps: Some(2_500), premium_slope_milli: Some(10_000), ..SPEC };
    let (mut flat, b) = funded_with(SPEC);
    assert!(filled(&open_with(&mut flat, &b, BULL, Side::Buy, "1", "100100", guaranteed("85000"))));
    let flat_premium = flat.engine.knock_out_standing(b.account)[&BULL].premium;
    let (mut h, a) = funded_with(rising);
    // The preview shows the rate the level will be set at, which the fill records and the account read holds.
    let preview = h.engine.preview_knock_out(a.account, BULL, Side::Buy, f("1"), Some(f("85000"))).expect("credited");
    let shown = preview.knock_out.expect("a knock-out's terms").premium;
    assert!(filled(&open_with(&mut h, &a, BULL, Side::Buy, "1", "100100", guaranteed("85000"))));
    let standing = h.engine.knock_out_standing(a.account)[&BULL];
    assert!(standing.premium > flat_premium, "{} against {}", standing.premium, flat_premium);
    assert_eq!(shown, standing.premium);
    assert!(h.engine.accounts()[&a.account].levels[&BULL].premium_tenth_bps.is_some());
    // The level fires at its recorded rate.
    let events = h.price(BTC, "70000");
    let paid = events.iter().find_map(|e| match e {
        Event::GuaranteedStopFilled(fill) => Some(fill.premium),
        _ => None,
    });
    assert_eq!(paid, Some(standing.premium), "{events:?}");
}

#[test]
fn an_add_keeps_the_premium_rate_recorded_with_the_level() {
    let rising = GuaranteedStopSpec { max_distance_bps: Some(2_500), premium_slope_milli: Some(10_000), ..SPEC };
    let (mut h, a) = funded_with(rising);
    assert!(filled(&open_with(&mut h, &a, BULL, Side::Buy, "1", "100100", guaranteed("85000"))));
    let held = h.engine.accounts()[&a.account].levels[&BULL].premium_tenth_bps.expect("recorded");
    // The price rises, so a level set now at the same figure would be much further away and pay a higher rate.
    h.advance(60_001);
    h.price(BTC, "110000");
    let preview = h.engine.preview_knock_out(a.account, BULL, Side::Buy, f("1"), Some(f("85000"))).expect("credited");
    assert!(filled(&open_with(&mut h, &a, BULL, Side::Buy, "1", "110100", guaranteed("85000"))));
    assert_eq!(h.engine.accounts()[&a.account].levels[&BULL].premium_tenth_bps, Some(held), "the rate stays");
    // The preview and the account read show the premium at that rate on both units.
    let standing = h.engine.knock_out_standing(a.account)[&BULL];
    assert_eq!(preview.knock_out.expect("a knock-out's terms").premium, standing.premium);
    let one_unit_at_held = {
        let (mut flat, b) = funded_with(rising);
        assert!(filled(&open_with(&mut flat, &b, BULL, Side::Buy, "2", "100100", guaranteed("85000"))));
        flat.engine.knock_out_standing(b.account)[&BULL].premium
    };
    assert_eq!(standing.premium, one_unit_at_held, "two units at the held rate, as if opened together");
}

#[test]
fn a_tier_floor_wider_than_the_unwidened_maximum_leaves_no_level_at_any_stress() {
    let multiples = Some(StressMultiples { level_1_bps: 30_000, level_2_bps: 30_000 });
    let (mut h, a) =
        funded_with(GuaranteedStopSpec { max_distance_bps: Some(400), stress_multiples: multiples, ..SPEC });
    let read = |h: &common::Harness| h.engine.margin_standing(a.account).expect("credited").max_leverage[&BULL];
    assert_eq!(read(&h), f("0"));
    // At stress level 1 the maximum widens to 12%, past tier 0's 5% floor, but the refusal does not come and go.
    h.operator_admin(AdminCommand::SetStressFloor { market: Some(BTC), level: 1 });
    assert_eq!(read(&h), f("0"));
    let events = open_with(&mut h, &a, BULL, Side::Buy, "1", "100100", guaranteed("92000"));
    assert!(matches!(refused(&events), Reject::KnockOutUnavailable { .. }), "{events:?}");
}
