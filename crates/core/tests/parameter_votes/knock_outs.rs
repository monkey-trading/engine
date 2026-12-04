//! Knock-outs under votes (`V103`): a voted listing of a market's knock-out markets, a voted relisting that moves the
//! family together, and the fast path's limits on a knock-out market and its underlying's reach over it.

use super::*;
use common::guaranteed::SPEC;
use common::knock_out::knock_out_of;
use engine_core::knock_out::KnockOutDirection;

const ETH_BULL: MarketId = 301;

/// A governed harness at the latest version with ETH offering guaranteed stops and ETH-BULL listed, all by vote.
fn listed() -> Harness {
    let mut h = governed_under(ProtocolVersion::LATEST, TTL);
    let eth = MarketSpec { guaranteed_stop: Some(SPEC), ..h.engine.markets()[&ETH].spec.clone() };
    vote_in(&mut h, 1, &AdminCommand::UpsertMarket(eth.clone()));
    let bull = knock_out_of(&eth, ETH_BULL, "ETH-USD-BULL", KnockOutDirection::Bull);
    let ceiling = h.engine.close_spread_ceilings().expect("adopted")[&ETH];
    let adopt = AdminCommand::AdoptCloseSpreadCeiling {
        market: ETH_BULL,
        max_close_spread_bps: ceiling,
        effective_at: 0,
        listing: Some(bull.clone()),
    };
    vote_in(&mut h, 2, &adopt);
    vote_in(&mut h, 3, &AdminCommand::UpsertMarket(bull));
    h
}

fn vote_in(h: &mut Harness, proposal: u64, command: &AdminCommand) {
    common::notes::vote_in(h, proposal, command);
}

#[test]
fn a_voted_relisting_of_an_underlying_moves_its_knock_outs_with_it() {
    let mut h = listed();
    assert!(h.engine.markets()[&ETH_BULL].spec.knock_out.is_some());
    let eth = h.engine.markets()[&ETH].spec.clone();
    let wider = eth.price_rules.max_divergence_bps - 10;
    let moved = MarketSpec {
        price_rules: engine_core::market::PriceRules { max_divergence_bps: wider, ..eth.price_rules },
        ..eth
    };
    vote_in(&mut h, 4, &AdminCommand::UpsertMarket(moved));
    assert_eq!(h.engine.markets()[&ETH].spec.price_rules.max_divergence_bps, wider);
    assert_eq!(h.engine.markets()[&ETH_BULL].spec.price_rules.max_divergence_bps, wider);
}

#[test]
fn the_fast_path_cannot_change_a_knock_outs_margin_band_and_an_underlyings_floor_reaches_it() {
    let mut h = listed();
    let bull = h.engine.baseline_spec(ETH_BULL).expect("listed");
    let raised = MarketSpec { margin_tiers: vec![Tier { up_to: None, bps: 500 }], ..bull };
    let events = pass(&mut h, 5, true, AdminCommand::UpsertMarket(raised));
    assert!(!events.iter().any(|e| matches!(e, Event::RestrictionApplied { .. })), "{events:?}");
    assert_eq!(h.engine.markets()[&ETH_BULL].spec.margin_tiers[0].bps, 1);
    // A vote's stress floor for the underlying holds its knock-out at the same level.
    let events = pass(&mut h, 6, true, AdminCommand::SetStressFloor { market: Some(ETH), level: 1 });
    assert!(events.iter().any(|e| matches!(e, Event::RestrictionApplied { .. })), "{events:?}");
    assert_eq!(h.engine.markets()[&ETH].stress.level, 1);
    assert_eq!(h.engine.markets()[&ETH_BULL].stress.level, 1);
}
