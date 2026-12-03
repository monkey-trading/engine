//! `Engine::preview_multi_order` prices each leg as the order fills it and reads the margin once on what the
//! legs leave, changing nothing.

use super::*;
use engine_core::MultiRefusal;

fn specs(of: &[(u32, Side, &str, &str)]) -> Vec<(u32, Side, engine_core::Fixed)> {
    of.iter().map(|&(market, side, qty, _)| (market, side, f(qty))).collect()
}

#[test]
fn the_preview_is_the_fill_the_order_gets_and_changes_nothing() {
    let (mut h, a) = book(V101, "100000");
    let root = h.engine.state_root();
    let preview = h.engine.preview_multi_order(a.account, &specs(&PAIR), false).expect("credited");
    assert_eq!(h.engine.state_root(), root, "a preview moves nothing");
    assert_eq!(preview.refused, None);
    let events = send(&mut h, &a, legs(&PAIR), false, None);
    let done = fills(&events);
    assert_eq!(preview.legs.len(), 2);
    for (leg, fill) in preview.legs.iter().zip(done) {
        assert_eq!((leg.market, leg.fill.qty, leg.fill.price), (fill.market, fill.qty, fill.price));
        assert_eq!(leg.fill.spread_bps, fill.spread_bps);
    }
    let standing = h.engine.margin_standing(a.account).expect("credited");
    assert_eq!(preview.initial_margin, standing.initial_margin);
    assert_eq!(preview.maintenance_margin, standing.maintenance_margin);
    assert_eq!(preview.equity, h.equity_and_margin(a.account).0);
}

#[test]
fn the_preview_refuses_as_the_order_does() {
    let (mut h, a) = book(V101, "60000");
    let over = [(BTC, Side::Buy, "10", "100000"), (ETH, Side::Sell, "500", "4000")];
    let preview = h.engine.preview_multi_order(a.account, &specs(&over), false).expect("credited");
    let Some(MultiRefusal { leg: None, reason }) = preview.refused else { panic!("{preview:?}") };
    let events = send(&mut h, &a, legs(&over), false, None);
    assert_eq!(rejected(&events), (None, &reason));

    let nothing_held = h.engine.preview_multi_order(a.account, &specs(&PAIR), true).expect("credited");
    assert_eq!(nothing_held.refused, Some(MultiRefusal { leg: Some(0), reason: Reject::ReduceOnly }));
    assert!(nothing_held.legs.is_empty());
    let one = h.engine.preview_multi_order(a.account, &specs(&PAIR[..1]), false).expect("credited");
    assert!(matches!(one.refused, Some(MultiRefusal { leg: None, reason: Reject::InvalidOrder { .. } })));
}

#[test]
fn before_v101_the_preview_refuses_as_the_order_does() {
    let (h, a) = book(V100, "100000");
    let preview = h.engine.preview_multi_order(a.account, &specs(&PAIR), false).expect("credited");
    assert_eq!(preview.refused, Some(MultiRefusal { leg: None, reason: Reject::BatchUnsupported }));
}
