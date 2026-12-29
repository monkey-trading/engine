//! The feeds' connections against the sources each genesis listing names.

use std::collections::BTreeMap;

use chrono::DateTime;
use engine_core::futures::FuturesContract;
use engine_core::market::ListedSource;

use crate::config::feeds::{Venue, VenueConnection, VenueSymbol};
use crate::config::feeds_tests::with_vendors;
use crate::config::{FeedProvider, NodeConfig};
use crate::test_support::dev_config_with_fixtures;

#[test]
fn a_connection_quotes_a_market_only_as_a_source_its_listing_names_under_its_product() {
    let cfg = dev_config_with_fixtures();
    cfg.refuse_unlisted_sources().unwrap();

    let mut renamed = dev_config_with_fixtures();
    let kraken = connection(&mut renamed, Venue::Kraken);
    kraken.symbols[0].symbol = "XBT/USD".into();
    let err = renamed.refuse_unlisted_sources().unwrap_err().to_string();
    let want =
        "feeds: kraken quotes market 1 (BTC-USD) under XBT/USD, but its listing names kraken's product as BTC/USD";
    assert_eq!(err, want);

    // A feed the mock stands in for is held to the listing as one in use is.
    let mut unnamed = dev_config_with_fixtures();
    assert_eq!(unnamed.feeds.provider, FeedProvider::Mock);
    let symbols = vec![VenueSymbol { market: 1, symbol: "BTCUSD".into(), contract: None }];
    let tradermade = VenueConnection::public(Venue::Tradermade, "wss://stream.tradermade.com/feedAdv".into(), symbols);
    unnamed.feeds.venues.as_mut().expect("dev names venues").connections.push(tradermade);
    let err = unnamed.refuse_unlisted_sources().unwrap_err().to_string();
    assert_eq!(err, "feeds: tradermade quotes market 1 (BTC-USD), whose listing names no source tradermade");
}

#[test]
fn a_futures_contract_is_quoted_under_the_symbol_its_listing_maps_it_to() {
    let mut cfg = futures_only();
    cfg.refuse_unlisted_sources().unwrap();
    let massive = &mut cfg.genesis.markets[0].sources[0];
    massive.contracts.insert("ESH7".into(), "ESH7X".into());
    let err = cfg.refuse_unlisted_sources().unwrap_err().to_string();
    let want =
        "feeds: massive quotes market 20 (US500) under ESH7, but its listing names massive's contract ESH7 as ESH7X";
    assert_eq!(err, want);
    cfg.genesis.markets[0].sources[0].contracts.remove("ESH7");
    let err = cfg.refuse_unlisted_sources().unwrap_err().to_string();
    assert!(err.ends_with("its listing names massive's contract ESH7 as nothing"), "{err}");
}

// Runs in the production lane too, which filters on `production_build`.
#[test]
fn a_production_build_refuses_a_source_a_listing_names_that_no_connection_quotes() {
    let mut cfg = with_vendors();
    cfg.feeds.provider = FeedProvider::Venues;
    cfg.genesis.markets.retain(|market| [1, 2].contains(&market.id));
    cfg.refuse_unconnected_sources(false).unwrap();
    let err = cfg.refuse_unconnected_sources(true).unwrap_err().to_string();
    for unmet in ["market 1 (BTC-USD) from bitstamp", "market 2 (ETH-USD) from bitstamp"] {
        assert!(err.contains(unmet), "{unmet}: {err}");
    }
    assert!(!err.contains("coinbase") && !err.contains("from kraken"), "{err}");
    cfg.genesis.markets.iter_mut().for_each(|market| market.sources.retain(|source| source.name != "bitstamp"));
    cfg.refuse_unconnected_sources(true).unwrap();
    // A mock feed connects no source.
    cfg.feeds.provider = FeedProvider::Mock;
    let err = cfg.refuse_unconnected_sources(true).unwrap_err().to_string();
    assert!(err.contains("market 1 (BTC-USD) from coinbase"), "{err}");

    // A futures market's contract the connections leave out.
    let mut futures = futures_only();
    futures.feeds.provider = FeedProvider::Venues;
    let from = DateTime::from_timestamp_millis(0).expect("in range");
    let us500 = &mut futures.genesis.markets[0];
    us500.contracts.push(FuturesContract { contract: "ESM7".into(), from });
    us500.sources[0].contracts.insert("ESM7".into(), "ESM7".into());
    let err = futures.refuse_unconnected_sources(true).unwrap_err().to_string();
    assert!(err.ends_with("market 20 (US500) contract ESM7 from massive"), "{err}");
}

// ── Helpers ──

/// `with_vendors` listing US 500 alone, on December and March from Massive, which its futures connection quotes.
fn futures_only() -> NodeConfig {
    let mut cfg = with_vendors();
    cfg.genesis.markets.retain(|market| market.id == 20);
    let from = DateTime::from_timestamp_millis(0).expect("in range");
    let us500 = &mut cfg.genesis.markets[0];
    us500.contracts = ["ESZ6", "ESH7"].map(|contract| FuturesContract { contract: contract.into(), from }).to_vec();
    us500.price_rules.min_sources = 1;
    let contracts = BTreeMap::from(["ESZ6", "ESH7"].map(|code| (code.to_owned(), code.to_owned())));
    us500.sources = vec![ListedSource { name: "massive".into(), product: "ES".into(), contracts }];
    cfg
}

/// `cfg`'s first connection to `venue`.
fn connection(cfg: &mut NodeConfig, venue: Venue) -> &mut VenueConnection {
    let venues = cfg.feeds.venues.as_mut().expect("the config names venues");
    venues.connections.iter_mut().find(|conn| conn.venue == venue).expect("a connection to the venue")
}
