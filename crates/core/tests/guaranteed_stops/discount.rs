//! A guaranteed stop's request at a discounted tier: the premium it holds back joins the requirement the tier's
//! discount lowers, so a stop that would leave equity short of the market's own bands plus the premium is taken
//! when the tier's discounted bands plus the premium fit.

use crate::common::close_spread::{NOTICE_MS, trade};
use crate::common::events::only_fill;
use crate::common::levels::{guaranteed, set, set_event};
use crate::common::portfolio::{pairs, params_with};
use crate::common::weekend::{client, genesis_with_params, globex};
use crate::common::{BTC, ETH, f};
use engine_core::Fixed;
use engine_core::command::AdminCommand;
use engine_core::event::Event;
use engine_core::guaranteed_stop::GuaranteedStopSpec;
use engine_core::listing_bounds::ListingNotice;
use engine_core::market::MarketSpec;
use engine_core::params::ProtocolParams;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;
use engine_core::volume_tier::{MIN_HOLD_MS, VolumeTier, launch_volume_tiers};

/// A 1.587% premium, so the premium on 9 BTC at a $98,000 stop is about $14,000.
const SPEC: GuaranteedStopSpec = GuaranteedStopSpec {
    premium_tenth_bps: 1_587,
    min_distance_bps: 100,
    gap_budget_bps: 500,
    cap_bps: 500,
    max_distance_bps: None,
    stress_multiples: None,
    premium_slope_milli: None,
};

#[test]
fn a_stop_whose_premium_fits_only_beside_the_discounted_bands_is_taken() {
    let tiers: Vec<VolumeTier> = launch_volume_tiers()
        .into_iter()
        .zip([(0, 0), (800_000, 1_000), (5_000_000, 2_000), (50_000_000, 3_000)])
        .map(|(tier, (threshold, margin_discount_bps))| VolumeTier {
            threshold: Fixed::from_int(threshold),
            day_divisor: 1,
            margin_discount_bps,
            ..tier
        })
        .collect();
    let params =
        ProtocolParams { volume_tiers: tiers, guaranteed_stop_total_cap_bps: 1_000, ..params_with(pairs(100)) };
    let mut h = genesis_with_params(ProtocolVersion::V106, globex(vec![]), 750, 0, params);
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
    let a = client(&mut h, 1, "100000");
    h.price(BTC, "100000");
    h.price(ETH, "4000");
    // $900k of BTC opens at tier 0's 10% ($90,000) and, held a minute, reaches tier 1, whose bands are 9% ($81,000).
    only_fill(&trade(&mut h, &a, BTC, Side::Buy, "9", "100000"));
    h.advance(MIN_HOLD_MS);
    h.price(BTC, "100000");
    h.price(ETH, "4000");
    assert_eq!(h.engine.volume_tier(a.account), 1);
    let before = h.engine.margin_standing(a.account).expect("credited").initial_margin;
    assert_eq!(before, f("81000"));
    // The premium joins the requirement: it fits beside $81,000 and not beside the market's own $90,000.
    assert_eq!(set_event(&set(&mut h, &a, BTC, guaranteed("98000"))), guaranteed("98000"));
    let held = h.engine.margin_standing(a.account).expect("credited").initial_margin;
    let premium = held - before;
    let equity = h.equity_and_margin(a.account).0;
    assert!(premium.is_positive() && equity >= held, "{premium} {equity}");
    assert!(equity < f("90000") + premium, "the market's bands would refuse it: {equity} {premium}");
}
