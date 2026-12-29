//! A market's guaranteed-stop spec: named at a first listing or by notice, then held to its launch bounds.

use crate::common::close_spread::NOTICE_MS;
use crate::common::guaranteed::{SPEC, SPEC_SLOPE, SPEC_V102, funded, funded_at};
use crate::common::levels::{guaranteed, open_with};
use crate::common::{BTC, ETH};
use engine_core::command::AdminCommand;
use engine_core::event::Event;
use engine_core::guaranteed_stop::{GuaranteedStopSpec, StressMultiples};
use engine_core::listing_bounds::ListingNotice;
use engine_core::market::MarketSpec;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{MarketId, Side};

fn notice(spec: GuaranteedStopSpec, effective_at: i64) -> ListingNotice {
    ListingNotice {
        spread_tiers: None,
        margin_tiers: None,
        markup_bps: None,
        weekend_margin_bps: None,
        price_rules: None,
        min_level_distance_bps: None,
        contracts: None,
        guaranteed_stop: Some(spec),
        effective_at,
        sources: None,
    }
}

fn relisting(h: &crate::common::Harness, market: MarketId, spec: Option<GuaranteedStopSpec>) -> AdminCommand {
    AdminCommand::UpsertMarket(MarketSpec { guaranteed_stop: spec, ..h.engine.markets()[&market].spec.clone() })
}

fn rejected(events: &[Event]) -> bool {
    matches!(events, [Event::AdminRejected { .. }])
}

fn applied(events: &[Event]) -> bool {
    events.contains(&Event::AdminApplied)
}

/// Names `spec` for `market` by a notice, and relists it once the notice takes effect, `price` its index.
pub(super) fn relist_by_notice(
    h: &mut crate::common::Harness,
    market: MarketId,
    price: &str,
    spec: GuaranteedStopSpec,
) {
    let at = h.ts + NOTICE_MS;
    assert!(applied(&h.operate(AdminCommand::AnnounceListing { market, notice: notice(spec, at) })));
    h.advance_to(at);
    h.price(market, price);
    assert!(applied(&h.operate(relisting(h, market, Some(spec)))));
}

#[test]
fn a_market_names_its_first_spec_only_by_notice_and_it_becomes_its_launch_spec() {
    let (mut h, a, _) = funded();
    let first = GuaranteedStopSpec {
        premium_tenth_bps: 30,
        min_distance_bps: 150,
        gap_budget_bps: 600,
        cap_bps: 400,
        max_distance_bps: None,
        stress_multiples: None,
        premium_slope_milli: None,
    };
    // ETH offers none, and no relisting adds one without a notice.
    assert!(rejected(&h.operate(relisting(&h, ETH, Some(first)))));
    let at = h.ts + NOTICE_MS;
    assert!(applied(&h.operate(AdminCommand::AnnounceListing { market: ETH, notice: notice(first, at) })));
    assert!(rejected(&h.operate(relisting(&h, ETH, Some(first)))), "before the notice's time");
    h.advance_to(at);
    h.price(ETH, "4000");
    assert!(applied(&h.operate(relisting(&h, ETH, Some(first)))));
    assert_eq!(h.engine.operator_bounds().launch_bands[&ETH].guaranteed_stop, Some(first));
    let events = open_with(&mut h, &a, ETH, Side::Buy, "1", "4000", guaranteed("3800"));
    assert!(events.iter().any(|e| matches!(e, Event::OrderAccepted { .. })), "{events:?}");
}

#[test]
fn a_spec_moves_from_its_launch_value_to_twice_it_and_its_cap_only_down() {
    let (mut h, _, _) = funded();
    let at = h.ts + NOTICE_MS;
    let with = |f: fn(GuaranteedStopSpec) -> GuaranteedStopSpec| f(SPEC);
    // Outside the bounds a notice is refused: a premium, distance or budget below launch or past twice it, a
    // cap above launch, and a spec out of range.
    let outside = [
        with(|s| GuaranteedStopSpec { premium_tenth_bps: s.premium_tenth_bps - 1, ..s }),
        with(|s| GuaranteedStopSpec { premium_tenth_bps: s.premium_tenth_bps * 2 + 1, ..s }),
        with(|s| GuaranteedStopSpec { min_distance_bps: s.min_distance_bps - 1, ..s }),
        with(|s| GuaranteedStopSpec { gap_budget_bps: s.gap_budget_bps * 2 + 1, ..s }),
        with(|s| GuaranteedStopSpec { cap_bps: s.cap_bps + 1, ..s }),
        with(|s| GuaranteedStopSpec { cap_bps: 0, ..s }),
    ];
    for spec in outside {
        assert!(
            rejected(&h.operate(AdminCommand::AnnounceListing { market: BTC, notice: notice(spec, at) })),
            "{spec:?}"
        );
    }
    let moved = GuaranteedStopSpec {
        premium_tenth_bps: 40,
        min_distance_bps: 200,
        gap_budget_bps: 1_000,
        cap_bps: 100,
        max_distance_bps: None,
        stress_multiples: None,
        premium_slope_milli: None,
    };
    assert!(applied(&h.operate(AdminCommand::AnnounceListing { market: BTC, notice: notice(moved, at) })));
    assert!(rejected(&h.operate(relisting(&h, BTC, Some(moved)))), "before the notice's time");
    h.advance_to(at);
    h.price(BTC, "100000");
    assert!(applied(&h.operate(relisting(&h, BTC, Some(moved)))));
    assert_eq!(h.engine.markets()[&BTC].spec.guaranteed_stop, Some(moved));
    // The launch spec still bounds it, and a listed market keeps its spec once it names one.
    assert_eq!(h.engine.operator_bounds().launch_bands[&BTC].guaranteed_stop, Some(SPEC));
    assert!(rejected(&h.operate(relisting(&h, BTC, None))));
}

#[test]
fn a_cap_above_the_headroom_below_stress_level_one_is_refused() {
    let (mut h, _, _) = funded();
    // The harness's level 1 starts at 80% utilisation, so a cap may be 20% of a house cap at most.
    let at = h.ts + NOTICE_MS;
    let wide = GuaranteedStopSpec { cap_bps: 2_001, ..SPEC };
    assert!(rejected(&h.operate(AdminCommand::AnnounceListing { market: ETH, notice: notice(wide, at) })));
    let edge = GuaranteedStopSpec { cap_bps: 2_000, ..SPEC };
    assert!(applied(&h.operate(AdminCommand::AnnounceListing { market: ETH, notice: notice(edge, at) })));
}

#[test]
fn a_premium_may_be_at_most_ten_percent_of_notional() {
    let (mut h, _, _) = funded();
    let at = h.ts + NOTICE_MS;
    let rate = |premium_tenth_bps| GuaranteedStopSpec { premium_tenth_bps, ..SPEC };
    assert!(rejected(&h.operate(AdminCommand::AnnounceListing { market: ETH, notice: notice(rate(10_001), at) })));
    assert!(applied(&h.operate(AdminCommand::AnnounceListing { market: ETH, notice: notice(rate(10_000), at) })));
}

/// A notice of `params`' stress settings from `effective_at`.
fn stress_notice(params: &engine_core::params::ProtocolParams, effective_at: i64) -> AdminCommand {
    AdminCommand::AnnounceParams(engine_core::operator_bounds::ParamsNotice {
        profit_fee_bps: None,
        closeout_level_bps: None,
        stress: Some(engine_core::operator_bounds::StressSettings::of(params)),
        profit_fee_curve: None,
        volume_tiers: None,
        rollover: None,
        corporate_bounds: None,
        portfolio_grid: None,
        effective_at,
        score_tiers: None,
        options: None,
        binaries: None,
        pre_open: None,
    })
}

#[test]
fn a_parameter_change_that_leaves_a_listed_cap_above_the_headroom_is_refused() {
    use crate::common::guaranteed::funded_with;
    // BTC's cap is 500 bps; level 1 starts at 80% utilisation, a 2000 bp headroom.
    let (mut h, _, _) = funded_with(SPEC, 100);
    let with_trigger = |h: &crate::common::Harness, utilisation_bps: i64| {
        let mut params = h.engine.params().expect("set").clone();
        params.stress_levels[1].trigger.as_mut().expect("level 1 has one").utilisation_bps = Some(utilisation_bps);
        params
    };
    let (tight, edge) = (with_trigger(&h, 9_600), with_trigger(&h, 9_500));
    let due = h.ts + NOTICE_MS;
    // One notice at a time: the tight headroom, 400 bps, is below BTC's cap and refused whatever the notice.
    assert!(applied(&h.operate(stress_notice(&tight, due))));
    h.advance_to(due);
    let before = h.engine.params().cloned();
    let events = h.operate(AdminCommand::SetParams(tight));
    assert!(
        matches!(events.last(), Some(Event::AdminRejected { reason }) if reason.contains("headroom")),
        "{events:?}"
    );
    assert_eq!(h.engine.params().cloned(), before);
    // A headroom equal to the cap applies.
    assert!(applied(&h.operate(stress_notice(&edge, h.ts + NOTICE_MS))));
    h.advance(NOTICE_MS);
    assert!(applied(&h.operate(AdminCommand::SetParams(edge))));
}

#[test]
fn before_v95_a_guaranteed_stop_or_its_notice_is_refused() {
    use crate::common::levels::{funded as levels_funded, open_with as open};
    let (mut h, a, _) = levels_funded();
    let events = open(&mut h, &a, BTC, Side::Buy, "1", "100000", guaranteed("98000"));
    assert!(matches!(
        crate::common::levels::refused(&events),
        engine_core::event::Reject::GuaranteedStopUnavailable { .. }
    ));
    let at = h.ts + NOTICE_MS;
    assert!(rejected(&h.operate(AdminCommand::AnnounceListing { market: ETH, notice: notice(SPEC, at) })));
}

#[test]
fn a_listing_before_the_activation_names_the_distances_that_become_launch_values() {
    let (h, _, _) = funded_at(ProtocolVersion::V102, SPEC_V102, 1_000);
    assert_eq!(h.engine.operator_bounds().launch_bands[&BTC].guaranteed_stop, Some(SPEC_V102));
}

#[test]
fn the_maximum_distance_and_the_stress_multiples_move_from_launch_to_twice_it() {
    let (mut h, _, _) = funded_at(ProtocolVersion::V102, SPEC_V102, 1_000);
    let at = h.ts + NOTICE_MS;
    let multiples = |level_1_bps, level_2_bps| Some(StressMultiples { level_1_bps, level_2_bps });
    let outside = [
        GuaranteedStopSpec { max_distance_bps: Some(999), ..SPEC_V102 },
        GuaranteedStopSpec { max_distance_bps: Some(2_001), ..SPEC_V102 },
        GuaranteedStopSpec { stress_multiples: multiples(29_999, 50_000), ..SPEC_V102 },
        GuaranteedStopSpec { stress_multiples: multiples(60_001, 70_000), ..SPEC_V102 },
        GuaranteedStopSpec { stress_multiples: multiples(40_000, 49_999), ..SPEC_V102 },
        GuaranteedStopSpec { stress_multiples: multiples(40_000, 100_001), ..SPEC_V102 },
        // A market keeps what it names.
        GuaranteedStopSpec { max_distance_bps: None, ..SPEC_V102 },
        GuaranteedStopSpec { stress_multiples: None, ..SPEC_V102 },
    ];
    for spec in outside {
        let announced = h.operate(AdminCommand::AnnounceListing { market: BTC, notice: notice(spec, at) });
        assert!(rejected(&announced), "{spec:?}");
    }
    let moved =
        GuaranteedStopSpec { max_distance_bps: Some(2_000), stress_multiples: multiples(60_000, 100_000), ..SPEC_V102 };
    relist_by_notice(&mut h, BTC, "100000", moved);
    assert_eq!(h.engine.markets()[&BTC].spec.guaranteed_stop, Some(moved));
    assert_eq!(h.engine.operator_bounds().launch_bands[&BTC].guaranteed_stop, Some(SPEC_V102));
}

#[test]
fn a_spec_that_names_no_distances_names_them_by_notice_and_they_become_launch_values() {
    let (mut h, _, _) = funded_at(ProtocolVersion::V97, SPEC, 1_000);
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V102 });
    assert_eq!(h.engine.operator_bounds().launch_bands[&BTC].guaranteed_stop, Some(SPEC));
    // The first ones named are any in range, and become the launch values the later ones are held to.
    let first = GuaranteedStopSpec {
        max_distance_bps: Some(800),
        stress_multiples: Some(StressMultiples { level_1_bps: 20_000, level_2_bps: 40_000 }),
        ..SPEC
    };
    relist_by_notice(&mut h, BTC, "100000", first);
    assert_eq!(h.engine.operator_bounds().launch_bands[&BTC].guaranteed_stop, Some(first));
    let at = h.ts + NOTICE_MS;
    let past = GuaranteedStopSpec { max_distance_bps: Some(1_601), ..first };
    assert!(rejected(&h.operate(AdminCommand::AnnounceListing { market: BTC, notice: notice(past, at) })));
    let edge = GuaranteedStopSpec { max_distance_bps: Some(1_600), ..first };
    assert!(applied(&h.operate(AdminCommand::AnnounceListing { market: BTC, notice: notice(edge, at) })));
}

#[test]
fn a_notice_names_the_distances_only_from_v102_and_a_spec_names_them_in_range() {
    let (mut h, _, _) = funded();
    let at = h.ts + NOTICE_MS;
    assert!(rejected(&h.operate(AdminCommand::AnnounceListing { market: BTC, notice: notice(SPEC_V102, at) })));
    let (mut h, _, _) = funded_at(ProtocolVersion::V102, SPEC_V102, 1_000);
    let at = h.ts + NOTICE_MS;
    let multiples = |level_1_bps, level_2_bps| Some(StressMultiples { level_1_bps, level_2_bps });
    // ETH names no spec yet: a first one is held to the ranges alone.
    let invalid = [
        GuaranteedStopSpec { max_distance_bps: Some(SPEC.min_distance_bps - 1), ..SPEC_V102 },
        GuaranteedStopSpec { max_distance_bps: Some(10_001), ..SPEC_V102 },
        GuaranteedStopSpec { stress_multiples: multiples(9_999, 50_000), ..SPEC_V102 },
        GuaranteedStopSpec { stress_multiples: multiples(30_000, 1_000_001), ..SPEC_V102 },
        GuaranteedStopSpec { stress_multiples: multiples(50_000, 30_000), ..SPEC_V102 },
    ];
    for spec in invalid {
        assert!(
            rejected(&h.operate(AdminCommand::AnnounceListing { market: ETH, notice: notice(spec, at) })),
            "{spec:?}"
        );
    }
    assert!(applied(&h.operate(AdminCommand::AnnounceListing { market: ETH, notice: notice(SPEC_V102, at) })));
}

#[test]
fn a_spec_names_its_maximum_distance_and_its_stress_multiples_in_either_order_each_becoming_a_launch_value() {
    let multiples = StressMultiples { level_1_bps: 20_000, level_2_bps: 40_000 };
    for maximum_first in [true, false] {
        let (mut h, _, _) = funded_at(ProtocolVersion::V97, SPEC, 1_000);
        h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V102 });
        let only_max = GuaranteedStopSpec { max_distance_bps: Some(800), ..SPEC };
        let only_multiples = GuaranteedStopSpec { stress_multiples: Some(multiples), ..SPEC };
        let (first, both) = if maximum_first {
            (only_max, GuaranteedStopSpec { stress_multiples: Some(multiples), ..only_max })
        } else {
            (only_multiples, GuaranteedStopSpec { max_distance_bps: Some(800), ..only_multiples })
        };
        relist_by_notice(&mut h, BTC, "100000", first);
        assert_eq!(h.engine.operator_bounds().launch_bands[&BTC].guaranteed_stop, Some(first));
        // The second field is named afterwards, any value in range, and the first stays what it was.
        relist_by_notice(&mut h, BTC, "100000", both);
        assert_eq!(h.engine.operator_bounds().launch_bands[&BTC].guaranteed_stop, Some(both));
        // Each is held to its launch value from then on: past twice either is refused, twice either is not.
        let at = h.ts + NOTICE_MS;
        let past_max = GuaranteedStopSpec { max_distance_bps: Some(1_601), ..both };
        let past_multiples = GuaranteedStopSpec {
            stress_multiples: Some(StressMultiples { level_1_bps: 40_001, level_2_bps: 80_000 }),
            ..both
        };
        for spec in [past_max, past_multiples] {
            assert!(rejected(&h.operate(AdminCommand::AnnounceListing { market: BTC, notice: notice(spec, at) })));
        }
        let twice = GuaranteedStopSpec {
            max_distance_bps: Some(1_600),
            stress_multiples: Some(StressMultiples { level_1_bps: 40_000, level_2_bps: 80_000 }),
            ..both
        };
        assert!(applied(&h.operate(AdminCommand::AnnounceListing { market: BTC, notice: notice(twice, at) })));
    }
}

#[test]
fn the_premium_slope_moves_from_launch_to_twice_it_and_is_held_once_named() {
    let (mut h, _, _) = funded_at(ProtocolVersion::V102, SPEC_SLOPE, 1_000);
    let at = h.ts + NOTICE_MS;
    let outside = [
        GuaranteedStopSpec { premium_slope_milli: Some(1_999), ..SPEC_SLOPE },
        GuaranteedStopSpec { premium_slope_milli: Some(4_001), ..SPEC_SLOPE },
        GuaranteedStopSpec { premium_slope_milli: None, ..SPEC_SLOPE },
    ];
    for spec in outside {
        assert!(
            rejected(&h.operate(AdminCommand::AnnounceListing { market: BTC, notice: notice(spec, at) })),
            "{spec:?}"
        );
    }
    let twice = GuaranteedStopSpec { premium_slope_milli: Some(4_000), ..SPEC_SLOPE };
    relist_by_notice(&mut h, BTC, "100000", twice);
    assert_eq!(h.engine.markets()[&BTC].spec.guaranteed_stop, Some(twice));
    assert_eq!(h.engine.operator_bounds().launch_bands[&BTC].guaranteed_stop, Some(SPEC_SLOPE));
}

#[test]
fn a_premium_slope_is_in_range_needs_a_maximum_distance_and_waits_for_the_version() {
    let (mut h, _, _) = funded_at(ProtocolVersion::V102, SPEC_V102, 1_000);
    let at = h.ts + NOTICE_MS;
    let invalid = [
        GuaranteedStopSpec { premium_slope_milli: Some(0), ..SPEC_V102 },
        GuaranteedStopSpec { premium_slope_milli: Some(1_000_001), ..SPEC_V102 },
        GuaranteedStopSpec { premium_slope_milli: Some(1_000), max_distance_bps: None, ..SPEC },
    ];
    for spec in invalid {
        assert!(
            rejected(&h.operate(AdminCommand::AnnounceListing { market: ETH, notice: notice(spec, at) })),
            "{spec:?}"
        );
    }
    assert!(applied(&h.operate(AdminCommand::AnnounceListing { market: ETH, notice: notice(SPEC_SLOPE, at) })));
    let (mut old, _, _) = funded();
    let at = old.ts + NOTICE_MS;
    assert!(rejected(&old.operate(AdminCommand::AnnounceListing { market: BTC, notice: notice(SPEC_SLOPE, at) })));
}
