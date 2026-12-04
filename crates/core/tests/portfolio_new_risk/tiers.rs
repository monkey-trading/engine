//! Earned leverage under portfolio margin (#913, D8 as revised on 17 November): each band of the initial
//! requirement keeps its tier's floor, so a lone position keeps its tier's leverage, while the credit on
//! matched exposure applies at every tier, so a hedged book may pass that leverage gross. `max_leverage`
//! keeps its meaning, a position opened alone, at every tier, hedged book or not.

use super::*;
use common::portfolio::params_with;
use common::weekend::{GOLD, OIL, genesis_with_params, globex};
use engine_core::params::ProtocolParams;
use engine_core::protocol::ProtocolVersion;
use engine_core::volume_tier::{TierMargin, VolumeTier, launch_volume_tiers};

#[test]
fn a_lone_position_keeps_its_tiers_leverage_and_a_hedged_book_passes_it_gross() {
    // Gold's bands are 1% to $2M; tier 0's floor is 5%, 20x. On $60k a lone $1.2M of gold is refused and
    // $1.18M fills.
    let mut h = tiered();
    let lone = client(&mut h, 1, "60000");
    let events = trade(&mut h, &lone, GOLD, Side::Buy, "600", "2000");
    let Reject::InsufficientMargin { required, .. } = rejection(&events) else { panic!("{events:?}") };
    assert_eq!(*required, f("60000"));
    only_fill(&trade(&mut h, &lone, GOLD, Side::Buy, "590", "2000"));
    // On the same $60k, $1M of gold against $900k of oil fills: about 32x gross.
    let hedged = client(&mut h, 2, "60000");
    only_fill(&trade(&mut h, &hedged, GOLD, Side::Buy, "500", "2000"));
    only_fill(&trade(&mut h, &hedged, OIL, Side::Sell, "12857.142857", "70"));
    let (equity, initial) = equity_and_initial(&h, &hedged);
    assert!(equity >= initial && initial < f("20000"), "{equity} against {initial}");
    assert_eq!(h.engine.volume_tier(hedged.account), 0);
}

#[test]
fn max_leverage_is_a_lone_positions_at_every_tier_hedged_or_not() {
    let mut h = tiered();
    let spec = h.engine.markets()[&GOLD].spec.clone();
    for tier in 0..4u8 {
        let a = client(&mut h, 10 + tier, "200000");
        // Each tier's threshold is a thousand dollars more: a lone BTC position held a minute counts it.
        if tier > 0 {
            only_fill(&trade(&mut h, &a, BTC, Side::Buy, &format!("0.0{tier}"), "100000"));
            h.advance(61_000);
            h.price(BTC, "100000");
            h.price(GOLD, "2000");
            h.price(OIL, "70");
        }
        assert_eq!(h.engine.volume_tier(a.account), usize::from(tier));
        let floor = TIER_FLOORS[usize::from(tier)];
        let expected = spec.max_leverage(TierMargin::floor(floor));
        assert_eq!(h.engine.margin_standing(a.account).expect("credited").max_leverage[&GOLD], expected, "{tier}");
        only_fill(&trade(&mut h, &a, GOLD, Side::Buy, "500", "2000"));
        only_fill(&trade(&mut h, &a, OIL, Side::Sell, "12857.142857", "70"));
        assert_eq!(h.engine.margin_standing(a.account).expect("credited").max_leverage[&GOLD], expected, "{tier}");
    }
}

#[test]
fn a_discount_takes_a_share_off_a_lone_positions_requirement_and_every_hedged_books_at_each_tier() {
    let mut h = discounted();
    let spec = h.engine.markets()[&GOLD].spec.clone();
    let mut hedged = Vec::new();
    for tier in 0..4u8 {
        let a = client(&mut h, 20 + tier, "200000");
        if tier > 0 {
            only_fill(&trade(&mut h, &a, BTC, Side::Buy, &format!("0.0{tier}"), "100000"));
            h.advance(61_000);
            h.price(BTC, "100000");
            h.price(GOLD, "2000");
            h.price(OIL, "70");
        }
        assert_eq!(h.engine.volume_tier(a.account), usize::from(tier));
        let discount = TIER_DISCOUNTS[usize::from(tier)];
        let margin = TierMargin { floor_bps: 0, discount_bps: discount, weekend_bps: 0 };
        let (_, base) = equity_and_initial(&h, &a);
        // A lone $1M of gold at its 1% band: the tier's share of $10,000 on top of what the account held.
        only_fill(&trade(&mut h, &a, GOLD, Side::Buy, "500", "2000"));
        let (_, lone) = equity_and_initial(&h, &a);
        assert_eq!(lone - base, f("10000").mul_bps(10_000 - discount), "tier {tier}");
        assert_eq!(
            h.engine.margin_standing(a.account).expect("credited").max_leverage[&GOLD],
            spec.max_leverage(margin)
        );
        // Hedged with $900k of oil in the same group, the requirement is below the two positions' alone, at
        // every tier, and falls with the tier.
        only_fill(&trade(&mut h, &a, OIL, Side::Sell, "12857.142857", "70"));
        let (equity, both) = equity_and_initial(&h, &a);
        assert!(equity >= both && both - base < f("19000").mul_bps(10_000 - discount), "tier {tier}");
        hedged.push(both - base);
        // Closing the gold leg alone gives up the group's credit and leaves $900k of oil at its discounted band: the
        // reduce is checked against it, its preview states it, and the fill leaves the account there.
        let preview = h.engine.preview_order(a.account, GOLD, Side::Sell, f("500"), true).expect("credited");
        assert_eq!(preview.refused, None, "tier {tier}");
        // The oil sold is 12,857.142857 barrels, a hair under $900k, so its band is a hair under $9,000.
        let oil = f("9000").mul_bps(10_000 - discount);
        let gap = (preview.initial_margin - (base + oil)).raw().abs();
        assert!(gap < f("0.001").raw(), "tier {tier}: {} against {}", preview.initial_margin, base + oil);
        only_fill(&trade(&mut h, &a, GOLD, Side::Sell, "500", "2000"));
        assert_eq!(equity_and_initial(&h, &a).1, preview.initial_margin, "tier {tier}");
    }
    assert!(hedged.windows(2).all(|pair| pair[1] < pair[0]), "{hedged:?}");
}

// ── Helpers ──

/// The margin discount of each tier `discounted`'s table names.
const TIER_DISCOUNTS: [i64; 4] = [0, 1_000, 2_000, 3_000];

/// `tiered`'s table at `V106`, with each tier's discount in place of its floor.
fn discounted() -> Harness {
    let tiers: Vec<VolumeTier> = (launch_volume_tiers().into_iter().enumerate())
        .map(|(n, tier)| VolumeTier {
            threshold: Fixed::from_int(1_000 * n as i64),
            day_divisor: 1,
            margin_discount_bps: TIER_DISCOUNTS[n],
            ..tier
        })
        .collect();
    let params = ProtocolParams { volume_tiers: tiers, ..params_with(pairs(100)) };
    let mut h = genesis_with_params(V106, globex(vec![]), 750, 0, params);
    h.price(BTC, "100000");
    h.price(ETH, "4000");
    h.price(GOLD, "2000");
    h.price(OIL, "70");
    h
}

const V106: ProtocolVersion = ProtocolVersion::V106;

/// The margin floor of each tier `tiered`'s table names: 5%, 2%, then none.
const TIER_FLOORS: [i64; 4] = [500, 200, 0, 0];

/// A `V84` log under the test grid whose tier table reaches tier `n` at $1,000 × n of counted volume, with
/// `TIER_FLOORS`; gold, oil, BTC and ETH priced.
fn tiered() -> Harness {
    let tiers: Vec<VolumeTier> = (launch_volume_tiers().into_iter().enumerate())
        .map(|(n, tier)| VolumeTier {
            threshold: Fixed::from_int(1_000 * n as i64),
            day_divisor: 1,
            margin_floor_bps: TIER_FLOORS[n],
            ..tier
        })
        .collect();
    let params = ProtocolParams { volume_tiers: tiers, ..params_with(pairs(100)) };
    let mut h = genesis_with_params(V84, globex(vec![]), 750, 0, params);
    h.price(BTC, "100000");
    h.price(ETH, "4000");
    h.price(GOLD, "2000");
    h.price(OIL, "70");
    h
}
