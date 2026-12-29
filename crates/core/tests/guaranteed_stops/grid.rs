//! A guaranteed stop's premium under a portfolio grid: held back from the portfolio requirement new risk
//! and a closing fill that raises it are checked against.

use crate::common::close_spread::{NOTICE_MS, trade};
use crate::common::events::{only_fill, rejection};
use crate::common::levels::{guaranteed, set, set_event};
use crate::common::portfolio::{genesis_with_grid, pairs, with_grid};
use crate::common::weekend::client;
use crate::common::{BTC, ETH, Harness, f};
use engine_core::command::AdminCommand;
use engine_core::event::{Event, Reject};
use engine_core::guaranteed_stop::GuaranteedStopSpec;
use engine_core::listing_bounds::ListingNotice;
use engine_core::market::MarketSpec;
use engine_core::params::ProtocolParams;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;

/// A 10% premium, so the premium on $1M of BTC outweighs the pair's whole portfolio requirement.
const SPEC: GuaranteedStopSpec = GuaranteedStopSpec {
    premium_tenth_bps: 10_000,
    min_distance_bps: 100,
    gap_budget_bps: 500,
    cap_bps: 500,
    max_distance_bps: None,
    stress_multiples: None,
    premium_slope_milli: None,
};

/// A `V97` log under the crypto offset group whose BTC offers guaranteed stops, and a client holding $150k, a
/// $1M BTC long and a $1M ETH short.
fn hedged() -> (Harness, crate::common::Client) {
    let mut h = genesis_with_grid(ProtocolVersion::V97, pairs(100), 750, 0);
    let cap = ProtocolParams { guaranteed_stop_total_cap_bps: 1_000, ..with_grid(&h, pairs(100)) };
    assert!(h.operate(AdminCommand::SetParams(cap)).contains(&Event::AdminApplied));
    let at = h.ts + NOTICE_MS;
    let notice = ListingNotice {
        spread_tiers: None,
        margin_tiers: None,
        markup_bps: None,
        weekend_margin_bps: None,
        price_rules: None,
        min_level_distance_bps: None,
        contracts: None,
        guaranteed_stop: Some(SPEC),
        effective_at: at,
        sources: None,
    };
    assert!(h.operate(AdminCommand::AnnounceListing { market: BTC, notice }).contains(&Event::AdminApplied));
    h.advance_to(at);
    let listing = MarketSpec { guaranteed_stop: Some(SPEC), ..h.engine.markets()[&BTC].spec.clone() };
    assert!(h.operate(AdminCommand::UpsertMarket(listing)).contains(&Event::AdminApplied));
    let a = client(&mut h, 1, "150000");
    h.price(BTC, "100000");
    h.price(ETH, "4000");
    only_fill(&trade(&mut h, &a, BTC, Side::Buy, "10", "100000"));
    only_fill(&trade(&mut h, &a, ETH, Side::Sell, "250", "4000"));
    (h, a)
}

#[test]
fn the_premium_joins_the_portfolio_requirement_and_a_close_that_raises_it_must_cover_both() {
    let (mut h, a) = hedged();
    let before = h.engine.margin_standing(a.account).expect("credited").initial_margin;
    assert_eq!(set_event(&set(&mut h, &a, BTC, guaranteed("98000"))), guaranteed("98000"));
    // 10% of the $980k of BTC at the stop's level joins the hedged pair's small requirement.
    let held = h.engine.margin_standing(a.account).expect("credited").initial_margin;
    assert_eq!(held - before, f("98000"));
    // Closing the ETH leg gives up the group's credit: BTC alone needs $100k with the premium on top, past the
    // $150k the account holds, so the close is refused naming both.
    let events = trade(&mut h, &a, ETH, Side::Buy, "250", "4000");
    let Reject::InsufficientMargin { required, .. } = rejection(&events) else { panic!("{events:?}") };
    assert_eq!(*required, f("198000"));
}
