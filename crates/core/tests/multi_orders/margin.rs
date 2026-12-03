//! The account's margin is checked once, on what every leg leaves it, under the rules a single fill is held to:
//! a hedge that needs the credit of both its legs opens, a roll that closes old risk as it opens new does, and
//! an order over its combined requirement is refused as a whole.

use super::*;
use common::weekend::{GOLD, OIL, chicago};
use engine_core::portfolio::PortfolioGrid;
use engine_core::weekend::WEEKEND_LEAD_MS;

/// $1M of BTC long and $1M of ETH short at the book's prices.
const MILLION_EACH: [(u32, Side, &str, &str); 2] = [(BTC, Side::Buy, "10", "100000"), (ETH, Side::Sell, "250", "4000")];

#[test]
fn a_hedged_pair_opens_that_leg_by_leg_margin_would_refuse() {
    // $60k holds neither $1M leg alone at its 10% bands, and the pair's portfolio requirement is about $32k.
    let (mut h, a) = book(V101, "60000");
    let (mut singles, b) = book(V101, "60000");
    let solo = trade(&mut singles, &b, BTC, Side::Buy, "10", "100000");
    assert!(matches!(&solo[..], [Event::OrderRejected { reason: Reject::InsufficientMargin { .. }, .. }]), "{solo:?}");
    let events = send(&mut h, &a, legs(&MILLION_EACH), false, None);
    assert_eq!(fills(&events).len(), 2, "{events:?}");
    let (equity, _) = h.equity_and_margin(a.account);
    assert!(equity >= h.engine.margin_standing(a.account).expect("credited").initial_margin);
}

#[test]
fn an_order_over_its_combined_requirement_is_refused_whole() {
    // $2M of ETH short over-hedges $1M of BTC long: the requirement is the portfolio's, past $60k.
    let (mut h, a) = book(V101, "60000");
    let over = legs(&[(BTC, Side::Buy, "10", "100000"), (ETH, Side::Sell, "500", "4000")]);
    let events = send(&mut h, &a, over, false, None);
    let (leg, reason) = rejected(&events);
    assert!(leg.is_none() && matches!(reason, Reject::InsufficientMargin { equity, required } if equity < required));
    assert!(h.engine.accounts()[&a.account].positions.is_empty());
}

#[test]
fn a_roll_opens_new_risk_as_it_closes_old() {
    // With no group to hedge in, $120k holds $1M of BTC long, and the ETH $1M long that opens as the BTC closes
    // would need $200k if the BTC stayed.
    let no_grid = || genesis_with_grid(V101, PortfolioGrid { groups: vec![] }, 750, 0);
    let (open, roll) =
        ((BTC, Side::Buy, "10", "100000"), [(ETH, Side::Buy, "250", "4000"), (BTC, Side::Sell, "10", "100000")]);
    let mut h = no_grid();
    let a = client(&mut h, 1, "120000");
    h.price(BTC, "100000");
    h.price(ETH, "4000");
    let first = send(&mut h, &a, legs(&[open, (ETH, Side::Buy, "0.01", "4000")]), false, None);
    assert_eq!(fills(&first).len(), 2, "{first:?}");
    let alone = trade(&mut h, &a, ETH, Side::Buy, "250", "4000");
    assert!(
        matches!(&alone[..], [Event::OrderRejected { reason: Reject::InsufficientMargin { .. }, .. }]),
        "{alone:?}"
    );
    let events = send(&mut h, &a, legs(&roll), false, None);
    assert_eq!(fills(&events).len(), 2, "{events:?}");
    let positions = &h.engine.accounts()[&a.account].positions;
    assert!(!positions.contains_key(&BTC) && positions[&ETH].qty > f("250"));
}

#[test]
fn with_no_group_an_order_over_its_combined_requirement_is_refused_whole() {
    let mut h = genesis_with_grid(V101, PortfolioGrid { groups: vec![] }, 750, 0);
    let a = client(&mut h, 1, "120000");
    h.price(BTC, "100000");
    h.price(ETH, "4000");
    // $2M long across two markets needs $200k of bands, and nothing hedges it.
    let both = legs(&[(BTC, Side::Buy, "10", "100000"), (ETH, Side::Buy, "250", "4000")]);
    let (leg, reason) = super::rollback::refused_as_if_not_run(&mut h, &a, both, false);
    assert!(leg.is_none() && matches!(reason, Reject::InsufficientMargin { .. }), "{reason:?}");
}

/// The order's refusal and the preview's for `specs`, which must be one and the same, with no leg named.
fn refused_alike(h: &mut Harness, a: &Client, specs: &[(u32, Side, &str, &str)]) -> Reject {
    let preview: Vec<_> = specs.iter().map(|&(market, side, qty, _)| (market, side, f(qty))).collect();
    let previewed = h.engine.preview_multi_order(a.account, &preview, false).expect("credited").refused;
    let events = send(h, a, legs(specs), false, None);
    let (leg, reason) = rejected(&events);
    assert!(leg.is_none(), "{events:?}");
    assert_eq!(previewed.map(|refusal| (refusal.leg, refusal.reason)), Some((None, reason.clone())), "the preview");
    reason.clone()
}

/// A leg as the tests write it: market, side, quantity and quoted price.
type Leg = (u32, Side, &'static str, &'static str);

/// A book holding $700k of oil on $60k, whose weekend margin is 7.5%, and a pair of crypto legs to add to it.
fn oil_book() -> (Harness, Client, [Leg; 2]) {
    let mut h = genesis_with_grid(V101, pairs(100), 750, 0);
    let a = client(&mut h, 1, "60000");
    h.price(OIL, "70");
    h.price(BTC, "100000");
    h.price(ETH, "4000");
    only_fill(&trade(&mut h, &a, OIL, Side::Buy, "10000", "70"));
    (h, a, [(BTC, Side::Buy, "1", "100000"), (ETH, Side::Buy, "2", "4000")])
}

#[test]
fn from_the_weekend_lead_the_combined_margin_holds_the_weekend_margin_of_a_held_market() {
    // Before the lead the pair fits the ordinary requirement.
    let (mut h, a, both) = oil_book();
    assert_eq!(fills(&send(&mut h, &a, legs(&both), false, None)).len(), 2);
    // From it, oil's 7.5% of $700k and the pair's bands leave $60k short, though the ordinary requirement fits.
    let (mut h, a, both) = oil_book();
    h.advance_to(chicago(2026, 10, 23, 16, 0) - WEEKEND_LEAD_MS);
    h.price(OIL, "70");
    h.price(BTC, "100000");
    h.price(ETH, "4000");
    let reason = refused_alike(&mut h, &a, &both);
    assert!(matches!(reason, Reject::WeekendMargin { equity, required } if equity < required), "{reason:?}");
}

#[test]
fn while_a_held_member_cannot_trade_the_combined_margin_counts_its_group_at_per_position_margin() {
    let mut h = genesis_with_grid(V101, pairs(100), 750, 0);
    let a = client(&mut h, 1, "150000");
    h.price(BTC, "100000");
    h.price(ETH, "4000");
    h.price(GOLD, "2000");
    only_fill(&trade(&mut h, &a, BTC, Side::Buy, "10", "100000"));
    only_fill(&trade(&mut h, &a, ETH, Side::Sell, "250", "4000"));
    // ETH's quotes go stale; BTC and gold still price. The pair is at its bands, $200k, against $150k of equity.
    h.advance(2_000);
    h.price(BTC, "100000");
    h.price(GOLD, "2000");
    let specs = [(BTC, Side::Buy, "0.1", "100000"), (GOLD, Side::Buy, "1", "2000")];
    let reason = refused_alike(&mut h, &a, &specs);
    assert!(matches!(reason, Reject::InsufficientMargin { required, .. } if required > f("200000")), "{reason:?}");
    // Once ETH prices again the credit returns and the same order fills.
    h.price(ETH, "4000");
    assert_eq!(fills(&send(&mut h, &a, legs(&specs), false, None)).len(), 2);
}
