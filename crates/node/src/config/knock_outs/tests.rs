//! Knock-out markets in a config: derived from their underlyings, held to them, and quoted with them.

use engine_core::close_spread::CloseSpreadCeiling;
use engine_core::knock_out::{KnockOutDirection, KnockOutSpec};
use engine_core::market::{MarketSpec, Tier};

use super::*;
use crate::config::VenueSymbol;
use crate::config::genesis::differing_terms;
use crate::feeds::configured_sources;
use crate::test_support::DEV_CONFIG as DEV;

/// `dev.toml` parsed with its `knock_outs` setting replaced by `setting`.
fn dev_with(setting: &str) -> NodeConfig {
    let dev = std::fs::read_to_string(DEV).unwrap();
    let text = dev.replace("knock_outs = [\"BTC-USD\"]", setting);
    assert!(text != dev || setting.starts_with("knock_outs = [\"BTC-USD\"]"), "the replacement must change the config");
    toml::from_str(&text).unwrap()
}

/// `dev.toml` with a written bull knock-out market of BTC-USD, `change`d from its underlying's terms.
fn written(change: impl FnOnce(&mut MarketSpec)) -> NodeConfig {
    let mut cfg = dev_with("");
    let btc = cfg.genesis.markets.iter().find(|m| m.symbol == "BTC-USD").unwrap().clone();
    let mut market = MarketSpec {
        id: 90,
        symbol: "BTC-USD-BULL".into(),
        margin_tiers: vec![Tier { up_to: None, bps: 1 }],
        weekend_margin_bps: 0,
        knock_out: Some(KnockOutSpec { direction: KnockOutDirection::Bull, underlying: btc.id }),
        ..btc
    };
    change(&mut market);
    cfg.genesis.close_spread_ceilings.push(CloseSpreadCeiling { market: 90, max_close_spread_bps: 100 });
    cfg.genesis.markets.push(market);
    cfg
}

/// The refusal `resolve_knock_outs` gives `cfg`.
fn refusal(mut cfg: NodeConfig) -> String {
    format!("{:#}", cfg.resolve_knock_outs().unwrap_err())
}

#[test]
fn a_named_underlying_gets_a_bull_and_a_bear_market_on_the_next_free_ids() {
    let mut cfg = dev_with("knock_outs = [\"BTC-USD\"]");
    let next = cfg.genesis.markets.iter().map(|m| m.id).max().unwrap() + 1;
    cfg.resolve_knock_outs().unwrap();
    cfg.validate().expect("the engine takes the derived listings and their ceilings");
    let btc = cfg.genesis.markets.iter().find(|m| m.symbol == "BTC-USD").unwrap();
    let listed: Vec<_> = cfg.genesis.markets.iter().filter(|m| m.knock_out.is_some()).collect();
    assert_eq!(listed.len(), 2);
    for (market, (id, symbol, direction)) in listed
        .iter()
        .zip([(next, "BTC-USD-BULL", KnockOutDirection::Bull), (next + 1, "BTC-USD-BEAR", KnockOutDirection::Bear)])
    {
        let expected = MarketSpec {
            id,
            symbol: symbol.into(),
            margin_tiers: vec![Tier { up_to: None, bps: 1 }],
            weekend_margin_bps: 0,
            knock_out: Some(KnockOutSpec { direction, underlying: btc.id }),
            ..btc.clone()
        };
        assert_eq!(**market, expected);
        let ceiling = |market| cfg.genesis.close_spread_ceilings.iter().find(|c| c.market == market).unwrap();
        assert_eq!(ceiling(id).max_close_spread_bps, ceiling(btc.id).max_close_spread_bps);
    }
}

#[test]
fn every_underlying_offering_a_guaranteed_stop_gets_knock_outs_that_match_it_term_by_term() {
    let mut cfg = dev_with("knock_outs = true");
    let before = cfg.genesis.markets.clone();
    let underlyings: Vec<_> = before.iter().filter(|m| m.guaranteed_stop.is_some()).collect();
    cfg.resolve_knock_outs().unwrap();
    cfg.validate().unwrap();
    let added = &cfg.genesis.markets[before.len()..];
    assert_eq!(added.len(), 2 * underlyings.len());
    let first = before.iter().map(|m| m.id).max().unwrap() + 1;
    for (n, market) in added.iter().enumerate() {
        let underlying = underlyings[n / 2];
        let direction = if n % 2 == 0 { KnockOutDirection::Bull } else { KnockOutDirection::Bear };
        let suffix = if n % 2 == 0 { "BULL" } else { "BEAR" };
        assert_eq!(market.id, first + n as u32);
        assert_eq!(market.symbol, format!("{}-{suffix}", underlying.symbol));
        assert_eq!(market.knock_out, Some(KnockOutSpec { direction, underlying: underlying.id }));
        assert_eq!(market.margin_tiers, [Tier { up_to: None, bps: 1 }]);
        assert_eq!(market.weekend_margin_bps, 0);
        assert!(differing_terms(market, underlying).is_empty(), "{} differs from {}", market.symbol, underlying.symbol);
        // Every other term is the underlying's.
        let rest = MarketSpec {
            id: underlying.id,
            symbol: underlying.symbol.clone(),
            margin_tiers: underlying.margin_tiers.clone(),
            weekend_margin_bps: underlying.weekend_margin_bps,
            knock_out: None,
            ..market.clone()
        };
        assert_eq!(&rest, underlying);
    }
    assert_eq!(cfg.genesis.close_spread_ceilings.len(), cfg.genesis.markets.len());
}

#[test]
fn knock_outs_of_a_market_that_cannot_have_them_are_refused() {
    for (setting, expected) in [
        ("knock_outs = [\"NOPE\"]", "names NOPE, which is not listed"),
        ("knock_outs = [\"BTC-USD\", \"BTC-USD\"]", "BTC-USD-BULL"),
    ] {
        let mut cfg = dev_with(setting);
        let result = cfg.resolve_knock_outs().and_then(|()| cfg.validate());
        assert!(format!("{:#}", result.unwrap_err()).contains(expected), "{setting}");
    }
    let mut cfg = dev_with("knock_outs = [\"BTC-USD\"]");
    cfg.genesis.markets[0].guaranteed_stop = None;
    let err = format!("{:#}", cfg.resolve_knock_outs().unwrap_err());
    assert!(err.contains("a knock-out or offers no guaranteed stop"), "{err}");
}

#[test]
fn a_written_knock_out_market_that_matches_its_underlying_loads() {
    let mut cfg = written(|_| {});
    cfg.resolve_knock_outs().unwrap();
    cfg.validate().unwrap();
}

#[test]
fn a_knock_out_market_with_another_price_rule_or_calendar_is_refused_naming_both_markets() {
    let rules = written(|m| m.price_rules.min_sources = 1);
    let err = refusal(rules);
    assert!(
        err.contains("knock-out market 90 (BTC-USD-BULL) differs from its underlying 1 (BTC-USD) in price rules"),
        "{err}"
    );
    let calendar = written(|m| {
        m.schedule = serde_json::from_value(serde_json::json!({ "kind": "weekly", "tz": "UTC", "windows": [{ "open": "Mon 00:00", "close": "Fri 00:00" }] })).unwrap();
    });
    let err = refusal(calendar);
    assert!(
        err.contains("knock-out market 90 (BTC-USD-BULL) differs from its underlying 1 (BTC-USD) in schedule"),
        "{err}"
    );
}

#[test]
fn a_feed_naming_a_knock_out_market_is_refused() {
    let mut cfg = written(|_| {});
    let venues = cfg.feeds.venues.as_mut().unwrap();
    venues.connections[0].symbols.push(VenueSymbol { market: 90, symbol: "BTC-USD-X".into(), contract: None });
    let err = refusal(cfg);
    assert!(err.contains("a feed names knock-out market 90 (BTC-USD-BULL)"), "{err}");
}

#[test]
fn the_derived_knock_out_markets_are_listed_and_no_feed_names_them() {
    let mut cfg = dev_with("knock_outs = [\"BTC-USD\"]");
    cfg.resolve_knock_outs().unwrap();
    cfg.validate().unwrap();
    let ids: Vec<_> = cfg.genesis.markets.iter().filter(|m| m.knock_out.is_some()).map(|m| m.id).collect();
    assert_eq!(ids.len(), 2);
    let sources = configured_sources(&cfg.feeds, &cfg.genesis.markets);
    assert!(!sources[&1].is_empty());
    assert!(ids.iter().all(|id| !sources.contains_key(id)), "the engine prices them from BTC-USD's quotes");
}
