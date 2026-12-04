//! A knock-out's level lies at least the tier's margin floor from the price the order opens at, so a tier caps a
//! knock-out's leverage as it caps a CFD's: 5% at tier 0 and 2% at tier 1.

mod common;

use common::knock_out::{BEAR, BULL, funded};
use common::{BTC, Client, Harness, f};
use engine_core::Fixed;
use engine_core::event::Event;
use engine_core::fixed::Rounding;
use engine_core::types::Side;
use engine_core::volume_tier::{DAY_MS, MIN_HOLD_MS};

/// The refusal of a one-unit buy at `level`, with the price it fills at.
fn preview(h: &Harness, a: &Client, market: u32, level: Fixed) -> (Option<engine_core::event::Reject>, Fixed) {
    let p = h.engine.preview_knock_out(a.account, market, Side::Buy, f("1"), Some(level)).expect("credited");
    (p.refused, p.fill.expect("it prices").price)
}

/// The levels at the floor and one USD inside it, on the side of `market`.
fn around_the_floor(h: &Harness, a: &Client, market: u32, bps: i64) -> [Fixed; 2] {
    let bull = market == BULL;
    let (_, price) = preview(h, a, market, if bull { f("1") } else { f("1000000") });
    let distance = price.mul_bps_rounded(bps, Rounding::Up);
    let at = if bull { price - distance } else { price + distance };
    let inside = if bull { at + f("1") } else { at - f("1") };
    [at, inside]
}

fn check(h: &Harness, a: &Client, bps: i64) {
    for market in [BULL, BEAR] {
        let [at, inside] = around_the_floor(h, a, market, bps);
        assert_eq!(preview(h, a, market, at).0, None, "market {market} at the floor");
        let refused = preview(h, a, market, inside).0;
        assert!(refused.is_some(), "market {market} just inside the floor");
        let tier = h.engine.volume_tier(a.account);
        assert!(format!("{refused:?}").contains(&format!("tier {tier}")), "{refused:?}");
    }
}

#[test]
fn tier_zero_holds_a_level_five_percent_from_the_price_and_tier_one_two() {
    let (mut h, a) = funded();
    assert_eq!(h.engine.volume_tier(a.account), 0);
    check(&h, &a, 500);
    // The same level is refused on the order itself, not only by the preview.
    let [_, inside] = around_the_floor(&h, &a, BULL, 500);
    let events = common::levels::open_with(
        &mut h,
        &a,
        BULL,
        Side::Buy,
        "1",
        "100000",
        common::levels::guaranteed(&inside.to_string()),
    );
    assert!(!events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
    reach_tier_one(&mut h, &a);
    check(&h, &a, 200);
}

/// Two days of $500k of BTC each held a minute count $1M, which reaches tier 1.
fn reach_tier_one(h: &mut Harness, a: &Client) {
    common::close_spread::fund(h, a, "900000");
    for _ in 0..2 {
        let events = common::levels::open_with(h, a, BTC, Side::Buy, "5", "100100", common::levels::levels(None, None));
        assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
        h.advance(MIN_HOLD_MS);
        h.price(BTC, "100000");
        h.advance(DAY_MS);
        h.price(BTC, "100000");
    }
    assert_eq!(h.engine.volume_tier(a.account), 1);
}

/// What opening a knock-out adds to the initial requirement: its held back loss and premium plus a band of about $10,
/// never the tier's floor.
fn check_margin(h: &mut Harness, a: &Client) {
    use common::levels::{guaranteed, open_with};
    let before = h.engine.margin_standing(a.account).expect("credited").initial_margin;
    let events = open_with(h, a, BULL, Side::Buy, "1", "100100", guaranteed("90000"));
    assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
    let standing = h.engine.knock_out_standing(a.account)[&BULL];
    let after = h.engine.margin_standing(a.account).expect("credited").initial_margin;
    let band = after - before - standing.margin - standing.premium;
    assert!(band.is_positive() && band < f("20"), "{band}");
}

#[test]
fn a_knock_outs_margin_is_its_maximum_loss_premium_and_one_basis_point_band_at_tier_zero() {
    let (mut h, a) = funded();
    assert_eq!(h.engine.volume_tier(a.account), 0);
    check_margin(&mut h, &a);
}

#[test]
fn the_same_holds_under_a_portfolio_grid_at_tiers_zero_and_one() {
    let (mut h, a) = common::knock_out::funded_with_grid();
    assert_eq!(h.engine.params().expect("set").portfolio_grid.groups.len(), 1, "the harness names a grid");
    assert_eq!(h.engine.volume_tier(a.account), 0);
    check_margin(&mut h, &a);
    let (mut h, a) = common::knock_out::funded_with_grid();
    reach_tier_one(&mut h, &a);
    check_margin(&mut h, &a);
}

#[test]
fn an_add_naming_the_held_level_meets_the_tiers_floor_from_the_price_it_adds_at() {
    use common::levels::{guaranteed, open_with};
    let (mut h, a) = funded();
    let events = open_with(&mut h, &a, BULL, Side::Buy, "1", "100100", guaranteed("94000"));
    assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
    // The price falls to within 1% of the level, where the same level is far inside the tier's 5%.
    h.price(BTC, "94500");
    let events = open_with(&mut h, &a, BULL, Side::Buy, "1", "94600", guaranteed("94000"));
    assert!(
        matches!(common::levels::refused(&events), engine_core::event::Reject::KnockOutUnavailable { .. }),
        "{events:?}"
    );
    let ladder = h.engine.quote(a.account, BULL, Side::Buy, f("1")).expect("it prices");
    assert!(matches!(ladder.declined, Some(engine_core::event::Reject::KnockOutUnavailable { .. })), "{ladder:?}");
}

#[test]
fn a_bear_and_a_guaranteed_stop_on_the_underlying_share_the_markets_cap() {
    use common::guaranteed::SPEC;
    use common::knock_out::{BEAR, funded_with};
    use common::levels::{guaranteed, open_with};
    use engine_core::event::{GuaranteedStopCapScope, Reject};
    use engine_core::guaranteed_stop::GuaranteedStopSpec;
    // A cap of $100k of notional at the level: a bull of 1 at 90,000 fits, and 0.1 of a bear at 110,000 does not.
    let (mut h, a) = funded_with(GuaranteedStopSpec { cap_bps: 1, ..SPEC });
    open_with(&mut h, &a, BULL, Side::Buy, "1", "100100", guaranteed("90000"));
    let events = open_with(&mut h, &a, BEAR, Side::Buy, "0.1", "100000", guaranteed("110000"));
    assert_eq!(common::levels::refused(&events), &Reject::GuaranteedStopCap { scope: GuaranteedStopCapScope::Market });
    // The underlying's own guaranteed stop counts as well.
    let events = open_with(&mut h, &a, BTC, Side::Buy, "0.2", "100100", guaranteed("90000"));
    assert_eq!(common::levels::refused(&events), &Reject::GuaranteedStopCap { scope: GuaranteedStopCapScope::Market });
}

#[test]
fn a_gap_settles_a_knock_outs_level_before_its_underlyings_resting_orders_are_judged() {
    use common::levels::{guaranteed, levels, open_with, order_with};
    let (mut h, _) = funded();
    // A wallet with $10,000 holds a bull of 1 with its level 6% below, and rests a small buy of the underlying.
    let b = Client::new(2);
    common::close_spread::attest(&mut h, &b);
    common::close_spread::fund(&mut h, &b, "10000");
    let events = open_with(&mut h, &b, BULL, Side::Buy, "1", "100100", guaranteed("94000"));
    assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
    let limit = engine_core::command::OrderKind::Limit { price: f("99000") };
    let events = order_with(&mut h, &b, BTC, Side::Buy, "0.1", limit, false, levels(None, None));
    assert!(events.iter().any(|e| matches!(e, Event::OrderAccepted { .. })), "{events:?}");
    // The price gaps through the level: the bull closes at it, which leaves cash for the order's margin, so it fills.
    h.price(BTC, "80000");
    let account = &h.engine.accounts()[&b.account];
    assert!(account.positions.get(&BULL).is_none_or(|p| p.qty.is_zero()), "{:?}", account.positions);
    assert_eq!(account.positions.get(&BTC).map(|p| p.qty), Some(f("0.1")), "{:?}", account.positions);
}

#[test]
fn the_ladder_declines_a_new_knock_out_when_no_resting_order_slot_is_free_for_its_level() {
    use common::levels::{levels, order_with};
    use engine_core::event::Reject;
    let (mut h, a) = funded();
    let limit = engine_core::command::OrderKind::Limit { price: f("90000") };
    // Tier 0 rests 25 orders, and a position's levels take a slot of their own.
    for _ in 0..25 {
        let events = order_with(&mut h, &a, BTC, Side::Buy, "0.01", limit.clone(), false, levels(None, None));
        assert!(events.iter().any(|e| matches!(e, Event::OrderAccepted { .. })), "{events:?}");
    }
    let quote = h.engine.quote(a.account, BULL, Side::Buy, f("1")).expect("it prices");
    assert!(matches!(quote.declined, Some(Reject::TierOrderLimit { tier: 0, max: 25 })), "{quote:?}");
}

#[test]
fn an_add_at_the_held_level_meets_the_distance_of_a_new_level_at_tier_two_too() {
    use common::levels::{guaranteed, open_with};
    let (mut h, a) = funded();
    // Tier 2 has no margin floor: five days of $5M of BTC held a minute count $25M.
    common::close_spread::fund(&mut h, &a, "30000000");
    for _ in 0..5 {
        let events = open_with(&mut h, &a, BTC, Side::Buy, "50", "100100", common::levels::levels(None, None));
        assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
        h.advance(MIN_HOLD_MS);
        h.price(BTC, "100000");
        h.advance(DAY_MS);
        h.price(BTC, "100000");
    }
    assert_eq!(h.engine.volume_tier(a.account), 2);
    // A bull of 0.01 with its level 1.1% below, which a new level may take at this tier.
    let events = open_with(&mut h, &a, BULL, Side::Buy, "0.01", "100100", guaranteed("98900"));
    assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
    // The price falls to 98,950, where the held level lies on the touch: a large add naming it is refused.
    h.price(BTC, "98950");
    let events = open_with(&mut h, &a, BULL, Side::Buy, "100", "99050", guaranteed("98900"));
    assert!(
        matches!(common::levels::refused(&events), engine_core::event::Reject::KnockOutUnavailable { .. }),
        "{events:?}"
    );
    let quote = h.engine.quote(a.account, BULL, Side::Buy, f("100")).expect("it prices");
    assert!(matches!(quote.declined, Some(engine_core::event::Reject::KnockOutUnavailable { .. })), "{quote:?}");
}
