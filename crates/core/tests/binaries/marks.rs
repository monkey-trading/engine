//! A binary's mark follows the index whether or not it can be quoted, and the shared per-expiry pricing a mark and a
//! quote read gives each strike what the quote of it alone gives.

use super::trading::f;
use super::*;
use engine_core::binary::{ExpiryPricing, quote};
use engine_core::types::Millis;

fn mark(h: &Harness, id: MarketId) -> Fixed {
    h.engine.markets()[&id].mark.expect("a listed binary has a mark")
}

#[test]
fn a_mark_follows_the_index_after_the_level_lapses_while_the_quote_is_refused() {
    let (mut h, _) = launched(params());
    set_level(&mut h, LEVEL);
    let market = super::trading::near_the_money(&h);
    let strike = h.engine.markets()[&market].spec.binary.as_ref().unwrap().strike;
    h.advance(600_001);
    h.price(BTC, "100000");
    assert!(h.engine.binary_quote(market).unwrap_err().contains("stale"));
    let before = mark(&h, market);
    // The index moves up 2% through a stale level: the yes mid at a strike near it rises.
    h.advance(1_000);
    h.price(BTC, "102000");
    assert!(h.engine.binary_quote(market).unwrap_err().contains("stale"));
    let after = mark(&h, market);
    assert!(after > before, "a rise of the index raised the mark: {before} to {after} at strike {strike}");
    // Down again, below where it began.
    h.advance(1_000);
    h.price(BTC, "98000");
    assert!(mark(&h, market) < before, "the mark followed the index down");
    // The mark is the yes mid the last level gives, as a fresh quote of it would.
    let spec = h.engine.markets()[&market].spec.binary.clone().unwrap();
    let p = params();
    let mid = ExpiryPricing::new(
        p.underlying(BTC).unwrap(),
        &spec.terms,
        p.price_tick_bps,
        LEVEL,
        h.engine.now(),
        spec.expiry_ms,
    )
    .unwrap()
    .mid(f("98000"), spec.strike)
    .unwrap();
    assert_eq!(mark(&h, market), mid);
}

#[test]
fn another_underlyings_price_leaves_a_binarys_mark_alone() {
    let (mut h, _) = launched(params());
    set_level(&mut h, LEVEL);
    let id = ladder(&h, ExpiryKind::Daily)[0];
    let frozen = mark(&h, id);
    h.price(common::ETH, "2000");
    assert_eq!(mark(&h, id), frozen);
}

#[test]
fn the_shared_pricing_gives_every_strike_of_a_ladder_the_quote_of_it_alone() {
    let (mut h, _) = launched(params());
    set_level(&mut h, LEVEL);
    let p = params();
    let model = p.underlying(BTC).unwrap();
    let mut compared = 0;
    for kind in [ExpiryKind::Daily, ExpiryKind::Weekly] {
        for spot in ["100000", "103500", "96250.5", "100000.25"] {
            for level in [2500, LEVEL, 9000] {
                h.advance(1_000);
                h.price(BTC, spot);
                for id in ladder(&h, kind) {
                    let spec = h.engine.markets()[&id].spec.binary.clone().unwrap();
                    let now: Millis = h.engine.now();
                    let shared =
                        ExpiryPricing::new(model, &spec.terms, p.price_tick_bps, level, now, spec.expiry_ms).unwrap();
                    let alone =
                        quote(model, &spec.terms, p.price_tick_bps, f(spot), spec.strike, level, now, spec.expiry_ms);
                    assert_eq!(
                        shared.quote(f(spot), spec.strike),
                        alone,
                        "{kind:?} strike {} at {spot}/{level}",
                        spec.strike
                    );
                    if let Ok(q) = alone {
                        assert_eq!(shared.mid(f(spot), spec.strike), Ok(q.mid));
                    }
                    compared += 1;
                }
            }
        }
    }
    assert!(compared > 100, "{compared} strikes compared");
}

#[test]
fn a_binary_strike_has_no_maximum_leverage_in_the_margin_standing() {
    let (h, client, market) = super::trading::market_ready();
    let standing = h.engine.margin_standing(client.account).expect("a credited account");
    assert!(standing.max_leverage.contains_key(&BTC), "an ordinary market keeps its leverage");
    let strikes = h.engine.markets().values().filter(|m| m.spec.binary.is_some()).count();
    assert!(strikes > 0 && h.engine.markets().contains_key(&market));
    let listed: Vec<_> =
        standing.max_leverage.keys().filter(|id| h.engine.markets()[*id].spec.binary.is_some()).collect();
    assert!(listed.is_empty(), "{listed:?}");
}
