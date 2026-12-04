//! Parameter votes held to the volume tier table's bounds: the vote that activates `V59` gives the
//! parameters the launch table, a voted table needs no notice but stays no more generous than
//! launch, and a voted relisting keeps each tier's spread within its launch spread to twice it. From
//! `V64` a voted table keeps each margin floor at or above launch's, and from `V66` each limit named
//! and at or below launch's.

use super::*;
use common::weekend::{genesis_with_tiers, globex};
use engine_core::Fixed;
use engine_core::spread_tier::SpreadTier;
use engine_core::volume_tier::{ACTIVATION_MARGIN_FLOORS_BPS, launch_volume_tiers};

/// `governed_under(V56)`, with BTC, ETH and AAPL relisted before their launch bands are recorded at
/// 1bp to $1m, 2bp to $5m and 5bp above: a first band a share cut or a demotion can charge twice. At
/// `governed`'s free first band no table less generous than launch is within the bound.
fn governed_priced_from_the_first_dollar() -> Harness {
    let mut h = Harness::v21();
    for market in [BTC, ETH, AAPL] {
        let spread_tiers = vec![
            SpreadTier::bps(Some(Fixed::from_int(1_000_000)), 1),
            SpreadTier::bps(Some(Fixed::from_int(5_000_000)), 2),
            SpreadTier::bps(None, 5),
        ];
        h.operator_admin(AdminCommand::UpsertMarket(MarketSpec {
            spread_tiers,
            ..h.engine.markets()[&market].spec.clone()
        }));
    }
    governed_from(h, ProtocolVersion::V56, TTL)
}

#[test]
fn a_voted_table_needs_no_notice_and_stays_no_more_generous_than_launch() {
    let mut h = governed_priced_from_the_first_dollar();
    let activate = AdminCommand::ActivateProtocol { version: ProtocolVersion::V59 };
    pass(&mut h, 1, false, activate.clone());
    h.advance(NOTICE_MS);
    assert_eq!(apply(&mut h, 1, activate).last(), Some(&Event::AdminApplied));
    assert_eq!(h.engine.params().expect("set").volume_tiers, launch_volume_tiers());
    let lower = with_params(&h, |params| params.volume_tiers[1].threshold = f("999999"));
    let wider = with_params(&h, |params| params.volume_tiers[3].best_price_share_bps = 30_000);
    let raised = with_params(&h, |params| params.volume_tiers[1].threshold = f("2000000"));
    for (proposal, command) in [(2, lower.clone()), (3, wider.clone()), (4, raised.clone())] {
        assert!(matches!(pass(&mut h, proposal, false, command).last(), Some(Event::ProposalScheduled { .. })));
    }
    h.advance(NOTICE_MS);
    rejected(&apply(&mut h, 2, lower), "stay at or above launch's");
    rejected(&apply(&mut h, 3, wider), "is above its launch value");
    assert_eq!(apply(&mut h, 4, raised).last(), Some(&Event::AdminApplied));
    assert_eq!(h.engine.params().expect("set").volume_tiers[1].threshold, f("2000000"));
    assert!(h.engine.operator_bounds().notice.is_none(), "no parameter notice was needed");
    // A voted relisting at 4bp to $5m is twice launch's 2bp for the market alone, but an account at
    // tier 1 at launch, now at tier 0, pays it from $250k where it paid 1bp to $500k.
    let mut spread_tiers = h.engine.operator_bounds().launch_bands[&BTC].spread_tiers.clone();
    spread_tiers[1] = SpreadTier::tenths(spread_tiers[1].up_to, 2 * spread_tiers[1].tenth_bps());
    let relisting =
        AdminCommand::UpsertMarket(MarketSpec { spread_tiers, ..h.engine.baseline_spec(BTC).expect("listed") });
    pass(&mut h, 5, false, relisting.clone());
    h.advance(NOTICE_MS);
    rejected(&apply(&mut h, 5, relisting), "market 1 at volume tier 0, for an account at tier 1 at launch");
}

#[test]
fn a_voted_table_keeps_each_margin_floor_at_or_above_launch() {
    let mut h = governed_priced_from_the_first_dollar();
    let activate = AdminCommand::ActivateProtocol { version: ProtocolVersion::V64 };
    pass(&mut h, 1, false, activate.clone());
    h.advance(NOTICE_MS);
    assert_eq!(apply(&mut h, 1, activate).last(), Some(&Event::AdminApplied));
    let cut = with_params(&h, |params| params.volume_tiers[0].margin_floor_bps = 200);
    let raised = with_params(&h, |params| params.volume_tiers[1].margin_floor_bps = 300);
    for (proposal, command) in [(2, cut.clone()), (3, raised.clone())] {
        assert!(matches!(pass(&mut h, proposal, false, command).last(), Some(Event::ProposalScheduled { .. })));
    }
    h.advance(NOTICE_MS);
    rejected(&apply(&mut h, 2, cut), "volume tier 0's margin_floor_bps 200 is below its launch value 500");
    assert_eq!(apply(&mut h, 3, raised).last(), Some(&Event::AdminApplied));
    assert_eq!(h.engine.params().expect("set").volume_tiers[1].margin_floor_bps, 300);
}

#[test]
fn a_genesis_that_names_the_floors_binds_a_voted_table_to_them() {
    // A fresh log's genesis names tier 0's 5% and tier 1's 2% under `V64`, and governance follows it.
    let mut tiers = launch_volume_tiers();
    tiers.iter_mut().zip(ACTIVATION_MARGIN_FLOORS_BPS).for_each(|(tier, floor)| tier.margin_floor_bps = floor);
    let mut h = genesis_with_tiers(ProtocolVersion::V64, globex(vec![]), 0, 0, tiers);
    let config = engine_core::StakingConfig {
        liquidity_floor: f("1000000"),
        epoch_ms: 24 * 60 * 60 * 1000,
        start_ms: h.ts,
        cooldown_ms: 3 * 24 * 60 * 60 * 1000,
    };
    h.operator_admin(AdminCommand::InitStaking(config));
    h.admin(AdminCommand::SetGovernance(GovernanceConfig { vote: VOTE, restriction_ttl_ms: TTL }));
    switch_rotation(&mut h, true);
    let cut = with_params(&h, |params| params.volume_tiers.iter_mut().for_each(|tier| tier.margin_floor_bps = 0));
    let raised = with_params(&h, |params| params.volume_tiers[0].margin_floor_bps = 600);
    for (proposal, command) in [(1, cut.clone()), (2, raised.clone())] {
        assert!(matches!(pass(&mut h, proposal, false, command).last(), Some(Event::ProposalScheduled { .. })));
    }
    h.advance(NOTICE_MS);
    rejected(&apply(&mut h, 1, cut), "volume tier 0's margin_floor_bps 0 is below its launch value 500");
    assert_eq!(apply(&mut h, 2, raised).last(), Some(&Event::AdminApplied));
    assert_eq!(h.engine.params().expect("set").volume_tiers[0].margin_floor_bps, 600);
}

#[test]
fn a_voted_table_keeps_each_limit_named_and_at_or_below_launch() {
    let mut h = governed_priced_from_the_first_dollar();
    let activate = AdminCommand::ActivateProtocol { version: ProtocolVersion::V66 };
    pass(&mut h, 1, false, activate.clone());
    h.advance(NOTICE_MS);
    assert_eq!(apply(&mut h, 1, activate).last(), Some(&Event::AdminApplied));
    let raised = with_params(&h, |params| params.volume_tiers[3].max_resting_orders = 251);
    let faster = with_params(&h, |params| params.volume_tiers[0].requests_per_second = 3);
    let unnamed = with_params(&h, |params| params.volume_tiers.iter_mut().for_each(|t| t.max_resting_orders = 0));
    let lower = with_params(&h, |params| params.volume_tiers[3].max_resting_orders = 200);
    for (proposal, command) in [(2, raised.clone()), (3, faster.clone()), (4, unnamed.clone()), (5, lower.clone())] {
        assert!(matches!(pass(&mut h, proposal, false, command).last(), Some(Event::ProposalScheduled { .. })));
    }
    h.advance(NOTICE_MS);
    rejected(&apply(&mut h, 2, raised), "volume tier 3's max_resting_orders 251 must be named and at most its launch");
    rejected(&apply(&mut h, 3, faster), "volume tier 0's requests_per_second 3 must be named and at most its launch");
    rejected(&apply(&mut h, 4, unnamed), "max_resting_orders 0 must be named");
    assert_eq!(apply(&mut h, 5, lower).last(), Some(&Event::AdminApplied));
    assert_eq!(h.engine.params().expect("set").volume_tiers[3].max_resting_orders, 200);
}

#[test]
fn a_voted_table_keeps_each_margin_discount_at_or_below_launch_and_zero_at_tier_0() {
    let mut h = governed_priced_from_the_first_dollar();
    let activate = AdminCommand::ActivateProtocol { version: ProtocolVersion::V106 };
    pass(&mut h, 1, false, activate.clone());
    h.advance(NOTICE_MS);
    assert_eq!(apply(&mut h, 1, activate).last(), Some(&Event::AdminApplied));
    // The activation gives a table no discount, so launch's is none and none can be voted in.
    let raised =
        with_params(&h, |params| params.volume_tiers[1..].iter_mut().for_each(|tier| tier.margin_discount_bps = 1_000));
    let first = with_params(&h, |params| params.volume_tiers[0].margin_discount_bps = 100);
    for (proposal, command) in [(2, raised.clone()), (3, first.clone())] {
        assert!(matches!(pass(&mut h, proposal, false, command).last(), Some(Event::ProposalScheduled { .. })));
    }
    h.advance(NOTICE_MS);
    rejected(&apply(&mut h, 2, raised), "volume tier 1's margin_discount_bps 1000 is above its launch value 0");
    rejected(&apply(&mut h, 3, first), "margin_discount_bps must be in 0..=5000, zero at tier 0");
    assert!(h.engine.params().expect("set").volume_tiers.iter().all(|tier| tier.margin_discount_bps == 0));
}
