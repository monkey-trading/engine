//! A refused multi-leg order and the rules of the versions before it: guaranteed stops (the notional the caps read,
//! the cap a leg that grows a stop's position meets, the premium the margin holds back) and a sub-account, whose
//! fills join its owner's emission period result. Each case compares the engine with one that only spent the nonce.

use super::rollback::{refused_as_if_not_run, refused_command};
use super::*;
use common::batch::multi_order_screened;
use common::guaranteed::funded_with;
use common::levels::{guaranteed, open_with, set};
use common::sub_accounts as subs;
use engine_core::command::AdminCommand;
use engine_core::emissions::{EmissionSchedule, TokenUnits};
use engine_core::event::GuaranteedStopCapScope;
use engine_core::guaranteed_stop::GuaranteedStopSpec;
use engine_core::listing_bounds::ListingNotice;
use engine_core::market::MarketSpec;
use engine_core::params::ProtocolParams;

/// BTC's guaranteed stops, capped at $100k of notional at their levels.
const SMALL: GuaranteedStopSpec = GuaranteedStopSpec {
    premium_tenth_bps: 20,
    min_distance_bps: 100,
    gap_budget_bps: 500,
    cap_bps: 1,
    max_distance_bps: None,
    stress_multiples: None,
    premium_slope_milli: None,
};

/// A `V101` log whose BTC offers guaranteed stops under `SMALL`, and a client holding 0.5 BTC under a guaranteed stop.
fn guarded() -> (Harness, Client) {
    let (mut h, a, _) = funded_with(SMALL, 1_000);
    h.admin(AdminCommand::ActivateProtocol { version: V101 });
    let opened = open_with(&mut h, &a, BTC, Side::Buy, "0.5", "100000", guaranteed("98000"));
    assert!(opened.iter().any(|event| matches!(event, Event::Fill(_))), "{opened:?}");
    (h, a)
}

#[test]
fn a_refusal_puts_back_the_guaranteed_notional_a_leg_that_grew_the_stop_added() {
    let (mut h, a) = guarded();
    // The BTC leg grows the guaranteed position to $88k of notional, within the cap; the ETH leg slips.
    let specs = legs(&[(BTC, Side::Buy, "0.4", "100000"), (ETH, Side::Buy, "1", "1000")]);
    let (leg, reason) = refused_as_if_not_run(&mut h, &a, specs, false);
    assert!(leg == Some(1) && matches!(reason, Reject::Slippage { .. }), "{reason:?}");
}

#[test]
fn a_leg_that_grows_a_guaranteed_stops_position_past_the_cap_is_refused_at_its_index() {
    let (mut h, a) = guarded();
    // 1.1 BTC at the 98000 stop is $107.8k, past the $100k cap, as a single order's add is.
    let specs = legs(&[(ETH, Side::Buy, "1", "4000"), (BTC, Side::Buy, "0.6", "100000")]);
    let (leg, reason) = refused_as_if_not_run(&mut h, &a, specs, false);
    assert_eq!((leg, reason), (Some(1), Reject::GuaranteedStopCap { scope: GuaranteedStopCapScope::Market }));
}

/// A premium of 10% of a stop's notional, so that BTC's, on a hedged pair, outweighs the pair's requirement.
const PREMIUM: GuaranteedStopSpec = GuaranteedStopSpec {
    premium_tenth_bps: 10_000,
    min_distance_bps: 100,
    gap_budget_bps: 500,
    cap_bps: 500,
    max_distance_bps: None,
    stress_multiples: None,
    premium_slope_milli: None,
};

#[test]
fn the_combined_margin_holds_back_the_premium_of_a_guaranteed_stop() {
    let mut h = genesis_with_grid(V101, pairs(100), 750, 0);
    let cap = ProtocolParams { guaranteed_stop_total_cap_bps: 1_000, ..common::portfolio::with_grid(&h, pairs(100)) };
    assert!(h.operate(AdminCommand::SetParams(cap)).contains(&Event::AdminApplied));
    let at = h.ts + common::close_spread::NOTICE_MS;
    let notice = ListingNotice {
        spread_tiers: None,
        margin_tiers: None,
        markup_bps: None,
        weekend_margin_bps: None,
        price_rules: None,
        min_level_distance_bps: None,
        contracts: None,
        guaranteed_stop: Some(PREMIUM),
        effective_at: at,
        sources: None,
    };
    assert!(h.operate(AdminCommand::AnnounceListing { market: BTC, notice }).contains(&Event::AdminApplied));
    h.advance_to(at);
    let listing = MarketSpec { guaranteed_stop: Some(PREMIUM), ..h.engine.markets()[&BTC].spec.clone() };
    assert!(h.operate(AdminCommand::UpsertMarket(listing)).contains(&Event::AdminApplied));
    let a = client(&mut h, 1, "150000");
    h.price(BTC, "100000");
    h.price(ETH, "4000");
    only_fill(&trade(&mut h, &a, BTC, Side::Buy, "10", "100000"));
    only_fill(&trade(&mut h, &a, ETH, Side::Sell, "250", "4000"));
    assert!(!set(&mut h, &a, BTC, guaranteed("98000")).is_empty());
    // Closing the ETH leg gives up the group's credit: BTC alone needs about $100k and its stop's premium holds back
    // $98k more, past the $150k the account holds, though the bands alone would fit.
    let specs = legs(&[(ETH, Side::Buy, "250", "4000"), (BTC, Side::Sell, "0.001", "100000")]);
    let (leg, reason) = refused_as_if_not_run(&mut h, &a, specs, true);
    let Reject::InsufficientMargin { required, .. } = reason else { panic!("{reason:?}") };
    assert!(leg.is_none() && required > f("190000"), "{required}");
}

#[test]
fn a_refusal_puts_back_the_owners_emission_period_result_a_sub_accounts_fill_joined() {
    let (mut h, owner, _) = subs::harness();
    let sub = subs::sub(&owner, 0);
    assert!(subs::open(&mut h, &owner, 0).iter().any(|event| matches!(event, Event::SubAccountOpened(_))));
    let schedule = EmissionSchedule { start_ms: h.ts, period_budget: TokenUnits(1_000_000_000_000_000_000_000) };
    h.operator_admin(AdminCommand::InitEmissions(schedule));
    h.admin(AdminCommand::ActivateProtocol { version: V101 });
    h.price(ETH, "4000");
    assert!(
        subs::transfer(&mut h, &owner, owner.account, sub, "50000")
            .iter()
            .any(|e| matches!(e, Event::FundsReceived(_)))
    );
    let bought = subs::trade(&mut h, &owner, sub, Side::Buy, "0.5", "100000");
    assert!(bought.iter().any(|event| matches!(event, Event::Fill(_))), "{bought:?}");
    // A partial close gives the owner a period result, a realised loss, before the order.
    let closed = subs::trade(&mut h, &owner, sub, Side::Sell, "0.1", "100000");
    assert!(closed.iter().any(|event| matches!(event, Event::Fill(_))), "{closed:?}");
    assert!(h.engine.period_results().contains_key(&owner.account), "the owner holds the result, not the sub-account");
    // The BTC leg closes the rest, a realised loss joining that result; the ETH leg slips.
    let specs = legs(&[(BTC, Side::Sell, "0.4", "100000"), (ETH, Side::Buy, "1", "1000")]);
    let n = nonce(&h, sub);
    let cmd = multi_order_screened(&h, &owner, (sub, owner.account), n, specs, false, None);
    let ((leg, reason), _) = refused_command(&mut h, (&owner, sub), cmd);
    assert!(leg == Some(1) && matches!(reason, Reject::Slippage { .. }), "{reason:?}");
}
