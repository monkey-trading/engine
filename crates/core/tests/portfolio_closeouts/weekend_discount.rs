//! A weekend gap's start under portfolio margin at a discounted volume tier (`V106`): each band is read at the
//! tier's discount, a weekend margin is not lowered by it and a group's credit applies, so the requirement and
//! the close-out's choice of step differ from an undiscounted account's holding the same book.

use super::*;
use common::USDJPY;
use common::portfolio::{group, member, params_with};
use common::weekend::{NIKKEI, OIL_WEEKEND_BPS, chicago, genesis_with_params, globex};
use engine_core::command::Command;
use engine_core::params::ProtocolParams;
use engine_core::types::Millis;
use engine_core::volume_tier::{VolumeTier, launch_volume_tiers};

const LATEST: ProtocolVersion = ProtocolVersion::LATEST;
/// Tier 3's discount, 30%, which the account reaches on its opening volume; the undiscounted table has none.
const DISCOUNTS: [i64; 4] = [0, 1_000, 2_000, 3_000];

/// Friday 23 October 2026's 16:00 Globex close in Chicago, which starts that weekend's gaps.
fn friday_close() -> Millis {
    chicago(2026, 10, 23, 16, 0)
}

/// A holder of the oil and gold group, $700k of oil long against $700k of gold short, of $253k of Nikkei, which
/// has a gap of its own, and of $200k of BTC, which has none, on tier 3 of a table whose discounts are `discounts`,
/// after oil falls to `oil` just before Friday's close. Oil carries a 7.5% weekend margin, Nikkei 1.5% and gold none.
fn book(discounts: [i64; 4], oil: &str) -> (Harness, Client) {
    let grid =
        PortfolioGrid { groups: vec![group("commodities", 100, vec![member(OIL, "1", 20), member(GOLD, "0.9", 20)])] };
    let thresholds = [0, 100_000, 300_000, 550_000];
    let tiers: Vec<VolumeTier> = launch_volume_tiers()
        .into_iter()
        .zip(thresholds.into_iter().zip(discounts))
        .map(|(tier, (threshold, margin_discount_bps))| VolumeTier {
            threshold: Fixed::from_int(threshold),
            day_divisor: 1,
            margin_discount_bps,
            ..tier
        })
        .collect();
    let params = ProtocolParams { volume_tiers: tiers, ..params_with(grid) };
    let mut h = genesis_with_params(LATEST, globex(vec![]), OIL_WEEKEND_BPS, 0, params);
    let a = client(&mut h, 1, "60000");
    let prices = |h: &mut Harness, oil: &str| {
        for (market, price) in [(OIL, oil), (GOLD, "2000"), (USDJPY, "150"), (NIKKEI, "38000"), (BTC, "100000")] {
            h.price(market, price);
        }
    };
    prices(&mut h, "70");
    only_fill(&trade(&mut h, &a, OIL, Side::Buy, "10000", "70"));
    only_fill(&trade(&mut h, &a, GOLD, Side::Sell, "350", "2000"));
    only_fill(&trade(&mut h, &a, NIKKEI, Side::Buy, "1000", "38000"));
    only_fill(&trade(&mut h, &a, BTC, Side::Buy, "2", "100000"));
    h.advance_to(friday_close() - 500);
    prices(&mut h, oil);
    assert_eq!(h.engine.volume_tier(a.account), 3);
    (h, a)
}

/// What `client` must have over the gaps, the same in every market that keeps one, and its equity.
fn over_the_gaps(h: &Harness, client: &Client) -> (Fixed, Fixed) {
    let required = h.engine.weekend_requirements(client.account);
    assert_eq!(required.keys().copied().collect::<Vec<_>>(), vec![NIKKEI, OIL], "gold keeps no gap");
    assert_eq!(required[&NIKKEI].required, required[&OIL].required);
    (required[&OIL].required, standing(h, client).0)
}

/// The markets the first command after Friday's close closes out, and the requirement it announces.
fn at_the_gaps(h: &mut Harness) -> (Vec<MarketId>, Option<Fixed>) {
    h.advance_to(friday_close() + 1_000);
    let events = h.cmd(Command::Tick);
    let margin = events.iter().find_map(|e| match e {
        Event::CloseOut { margin, .. } => Some(*margin),
        _ => None,
    });
    (liquidations(&events), margin)
}

#[test]
fn the_discount_lowers_the_bands_and_not_the_weekend_margin_in_the_gaps_requirement() {
    // Oil's weekend margin, 7.5%, is over its discounted bands and gold's, matched with it, is credited, so the
    // discount takes 30% off BTC's 10% band alone: $6,000 of the $36,485 the same book needs undiscounted.
    let (u, a) = book([0; 4], "67.5");
    let (d, b) = book(DISCOUNTS, "67.5");
    assert_eq!((over_the_gaps(&d, &b).0, over_the_gaps(&u, &a).0), (f("30485.000000001"), f("36485.000000001")));
}

#[test]
fn between_the_discounted_and_undiscounted_requirements_only_the_undiscounted_account_is_closed_out() {
    let (mut undiscounted, u) = book([0; 4], "67.5");
    let (mut discounted, d) = book(DISCOUNTS, "67.5");
    let ((need_u, equity_u), (need_d, equity_d)) = (over_the_gaps(&undiscounted, &u), over_the_gaps(&discounted, &d));
    assert_eq!(equity_u, equity_d);
    assert!(need_d < equity_d && equity_d < need_u, "{need_d} under {equity_d} under {need_u}");
    // Undiscounted, Nikkei closes alone, the least notional restoring the level; discounted, nothing closes.
    assert_eq!(at_the_gaps(&mut undiscounted), (vec![NIKKEI], Some(need_u)));
    assert_eq!(at_the_gaps(&mut discounted), (vec![], None));
}

#[test]
fn below_the_discounted_requirement_the_close_out_closes_the_step_that_restores_the_level() {
    // Oil at 67: $29,028 against the $30,110 a discounted account needs. Nikkei closes alone, which restores
    // the level, while the same book undiscounted needs its oil closed too.
    let (mut h, a) = book(DISCOUNTS, "67");
    let (need, equity) = over_the_gaps(&h, &a);
    assert_eq!(need, f("30110.000000001"));
    assert!(equity < need);
    assert_eq!(at_the_gaps(&mut h), (vec![NIKKEI], Some(need)));
    let (mut undiscounted, u) = book([0; 4], "67");
    let need = over_the_gaps(&undiscounted, &u).0;
    assert_eq!(at_the_gaps(&mut undiscounted), (vec![NIKKEI, OIL], Some(need)));

    // At 66.5 Nikkei alone no longer restores it, and oil closes alone.
    let (mut h, a) = book(DISCOUNTS, "66.5");
    let need = over_the_gaps(&h, &a).0;
    assert_eq!(need, f("29735.000000001"));
    assert_eq!(at_the_gaps(&mut h), (vec![OIL], Some(need)));
    assert_eq!(held(&h, &a), (Fixed::ZERO, f("-350")));
}

/// `client`'s oil and gold quantities.
fn held(h: &Harness, client: &Client) -> (Fixed, Fixed) {
    let acct = &h.engine.accounts()[&client.account];
    (acct.position(OIL).qty, acct.position(GOLD).qty)
}
