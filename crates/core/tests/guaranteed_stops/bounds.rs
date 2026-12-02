//! A market's guaranteed-stop spec: named at a first listing or by notice, then held to its launch bounds.

use crate::common::close_spread::NOTICE_MS;
use crate::common::guaranteed::{SPEC, funded};
use crate::common::levels::{guaranteed, open_with};
use crate::common::{BTC, ETH};
use engine_core::command::AdminCommand;
use engine_core::event::Event;
use engine_core::guaranteed_stop::GuaranteedStopSpec;
use engine_core::listing_bounds::ListingNotice;
use engine_core::market::MarketSpec;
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

#[test]
fn a_market_names_its_first_spec_only_by_notice_and_it_becomes_its_launch_spec() {
    let (mut h, a, _) = funded();
    let first = GuaranteedStopSpec { premium_tenth_bps: 30, min_distance_bps: 150, gap_budget_bps: 600, cap_bps: 400 };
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
    let moved =
        GuaranteedStopSpec { premium_tenth_bps: 40, min_distance_bps: 200, gap_budget_bps: 1_000, cap_bps: 100 };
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
