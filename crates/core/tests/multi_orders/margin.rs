//! The account's margin is checked once, on what every leg leaves it, under the rules a single fill is held to:
//! a hedge that needs the credit of both its legs opens, a roll that closes old risk as it opens new does, and
//! an order over its combined requirement is refused as a whole.

use super::*;
use engine_core::portfolio::PortfolioGrid;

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
