//! Which series a price or a surface reprices, a surface's lifetime, an expiry's precision, and the corporate
//! actions a series refuses.

use super::*;
use engine_core::corporate::{Adjustment, CorporateAction};

#[test]
fn a_surface_for_a_fraction_of_a_millisecond_is_refused_and_leaves_the_neighbours_surface_alone() {
    let mut h = launched();
    let when = expiry(&h, 30);
    list(&mut h, series(FIRST, OptionKind::Call, "100000", when));
    let fraction = when + chrono::Duration::nanoseconds(1);
    refused(&surface(&mut h, BTC, fraction, "0.6", "0"), "whole millisecond");
    assert_eq!(h.engine.option_surface(BTC, when.timestamp_millis()), None);
    assert_eq!(mark(&h, FIRST), None);
}

#[test]
fn an_option_series_takes_no_corporate_action() {
    let mut h = launched();
    let when = expiry(&h, 30);
    let equity = MarketSpec {
        asset_class: AssetClass::Equity,
        schedule: common::us_equities(),
        ..series(FIRST, OptionKind::Call, "100000", when)
    };
    assert_eq!(list(&mut h, equity), [Event::AdminApplied]);
    let action = |adjustment| CorporateAction {
        id: "split".into(),
        market: FIRST,
        previous_close: common::ny(2026, 10, 28, 16, 0),
        ex_open: common::ny(2026, 10, 29, 9, 30),
        adjustment,
    };
    refused(
        &h.operate(AdminCommand::ScheduleCorporateAction(action(Adjustment::Split { new_units: 2, old_units: 1 }))),
        "takes no corporate action",
    );
    let dividend = Adjustment::Dividend { gross_per_unit: f("1"), withholding_rate: Fixed::ZERO };
    refused(&h.operate(AdminCommand::ScheduleCorporateAction(action(dividend))), "takes no corporate action");
}

#[test]
fn a_price_reprices_only_its_own_underlyings_series_and_a_surface_only_its_own_expiry() {
    let mut h = launched();
    let (near, far) = (expiry(&h, 10), expiry(&h, 40));
    let on = |id, kind, strike: &str, when, underlying| {
        let spec = series(id, kind, strike, when);
        MarketSpec { option: spec.option.clone().map(|o| OptionSpec { underlying, ..o }), ..spec }
    };
    list(&mut h, on(FIRST, OptionKind::Call, "100000", near, BTC));
    list(&mut h, on(FIRST + 1, OptionKind::Call, "100000", far, BTC));
    list(&mut h, on(FIRST + 2, OptionKind::Call, "100000", near, ETH));
    let (btc_near, btc_far, eth_near) = (FIRST, FIRST + 1, FIRST + 2);
    h.price(ETH, "100000");
    surface(&mut h, BTC, near, "0.6", "0");
    surface(&mut h, BTC, far, "0.6", "0");
    surface(&mut h, ETH, near, "0.6", "0");
    let held = (mark(&h, btc_near), mark(&h, btc_far), mark(&h, eth_near));
    assert!(held.0.is_some() && held.1.is_some() && held.2.is_some(), "{held:?}");

    // A BTC price moves BTC's series and leaves ETH's where its own price left it.
    h.advance(1_000);
    h.price(BTC, "110000");
    assert_ne!(mark(&h, btc_near), held.0);
    assert_ne!(mark(&h, btc_far), held.1);
    assert_eq!(mark(&h, eth_near), held.2);

    // A surface for one expiry reprices that expiry and not the other, whose mark keeps its time.
    let (before_near, before_far) = (mark(&h, btc_near), mark(&h, btc_far));
    h.advance(60_000);
    // A minute allows a tenth of the level step of a ten-minute lifetime, 0.01: 0.005 is inside it.
    assert_eq!(surface(&mut h, BTC, near, "0.605", "0").last(), Some(&Event::AdminApplied));
    assert_ne!(mark(&h, btc_near), before_near);
    assert_eq!(mark(&h, btc_far), before_far);
}

#[test]
fn a_surface_prices_through_its_last_millisecond_of_lifetime_and_not_the_next() {
    let mut h = launched();
    let when = expiry(&h, 30);
    list(&mut h, series(FIRST, OptionKind::Call, "100000", when));
    surface(&mut h, BTC, when, "0.6", "0");
    let set_at = h.ts;
    h.advance_to(set_at + bounds().surface_ttl_ms);
    h.price(BTC, "101000");
    let at_the_end = mark(&h, FIRST);
    assert_eq!(
        at_the_end,
        Some(price(OptionKind::Call, f("101000"), f("100000"), f("0.6"), when.timestamp_millis() - h.ts).unwrap())
    );
    h.advance(1);
    h.price(BTC, "102000");
    assert_eq!(mark(&h, FIRST), at_the_end, "a surface older than its lifetime reprices nothing");
}

#[test]
fn the_surface_of_a_passed_expiry_is_dropped_with_the_next_price() {
    let mut h = launched();
    let when = expiry(&h, 1);
    list(&mut h, series(FIRST, OptionKind::Call, "95000", when));
    surface(&mut h, BTC, when, "0.6", "0");
    assert!(h.engine.option_surface(BTC, when.timestamp_millis()).is_some());
    let with_surface = h.engine.state_root();
    h.advance_to(when.timestamp_millis());
    h.price(BTC, "100000");
    assert_eq!(h.engine.option_surface(BTC, when.timestamp_millis()), None);
    assert_eq!(mark(&h, FIRST), Some(f("5000")));
    assert_ne!(h.engine.state_root(), with_surface);
    // A replay drops it the same way.
    let mut replica = engine_core::Engine::new();
    for sequenced in &h.log {
        replica.apply(sequenced).unwrap();
    }
    assert_eq!(replica.state_root(), h.engine.state_root());
}

/// Two underlyings with a series at each of two expiries: every mark, in the order BTC near, BTC far, ETH near,
/// ETH far.
fn grid(h: &Harness) -> [Option<Fixed>; 4] {
    [mark(h, FIRST), mark(h, FIRST + 1), mark(h, FIRST + 2), mark(h, FIRST + 3)]
}

#[test]
fn a_price_and_a_surface_reprice_only_the_series_of_their_underlying_and_expiry_inside_the_lifetime() {
    let mut h = launched_with(OptionConfig { max_series: 4, ..bounds() });
    let (near, far) = (expiry(&h, 10), expiry(&h, 40));
    for (offset, (underlying, strike, when)) in
        [(BTC, "100000", near), (BTC, "100000", far), (ETH, "3000", near), (ETH, "3000", far)].into_iter().enumerate()
    {
        let spec = series(FIRST + offset as MarketId, OptionKind::Call, strike, when).with_underlying(underlying);
        assert_eq!(list(&mut h, spec), [Event::AdminApplied]);
    }
    h.price(ETH, "3000");
    for (underlying, when) in [(BTC, near), (BTC, far), (ETH, near), (ETH, far)] {
        assert_eq!(surface(&mut h, underlying, when, "0.6", "0").last(), Some(&Event::AdminApplied));
    }
    let set_at = h.ts;
    let ttl = bounds().surface_ttl_ms;
    let first = grid(&h);
    assert!(first.iter().all(Option::is_some), "{first:?}");

    // A new surface for ETH's far expiry reprices that series alone, though BTC's far series shares its
    // expiry: the others keep the marks they were last priced at, however much time has passed.
    h.advance(60_000);
    assert_eq!(surface(&mut h, ETH, far, "0.605", "0").last(), Some(&Event::AdminApplied));
    let after_surface = grid(&h);
    assert_eq!(after_surface[..3], first[..3]);
    assert_ne!(after_surface[3], first[3]);

    // A price on BTC reprices both of BTC's series and neither of ETH's.
    h.advance(1_000);
    h.price(BTC, "101000");
    let after_btc = grid(&h);
    assert_ne!(after_btc[0], after_surface[0]);
    assert_ne!(after_btc[1], after_surface[1]);
    assert_eq!(after_btc[2..], after_surface[2..]);

    // And a price on ETH reprices both of ETH's and neither of BTC's.
    h.price(ETH, "3100");
    let after_eth = grid(&h);
    assert_eq!(after_eth[..2], after_btc[..2]);
    assert_ne!(after_eth[2], after_btc[2]);
    assert_ne!(after_eth[3], after_btc[3]);

    // A surface set at `set_at` prices through `set_at + ttl`, for every series it serves.
    h.advance_to(set_at + ttl);
    h.price(BTC, "102000");
    h.price(ETH, "3200");
    let at_the_end = grid(&h);
    assert!(at_the_end.iter().zip(&after_eth).all(|(now, before)| now != before), "{at_the_end:?}");

    // One millisecond on, the three surfaces set at `set_at` price nothing and ETH's far one, set a minute
    // later, still does.
    h.advance(1);
    h.price(BTC, "103000");
    h.price(ETH, "3300");
    let past = grid(&h);
    assert_eq!(past[..3], at_the_end[..3]);
    assert_ne!(past[3], at_the_end[3]);
}
