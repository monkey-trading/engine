use super::*;

use crate::alerts::{Severity, capture};
use crate::test_support::dev_config;

#[test]
fn only_a_per_connection_episode_of_a_symbol_no_connection_quotes_is_resolved() {
    let mut feeds = dev_config().feeds;
    feeds.provider = FeedProvider::Venues;
    let kraken = feeds.venues.as_ref().unwrap().connections.iter().find(|conn| conn.venue.name() == "kraken").unwrap();
    let (url, quoted) = (kraken.url.clone(), kraken.symbols[0].symbol.clone());
    let key =
        |alert: &str, feed: &str, symbol: &str| format!("{alert}{{feed={feed},market=1,symbol={symbol},venue=kraken}}");
    let restored = [
        key("feed_source_mismatch", &url, "GONE/USD"),
        key("venue_symbol_silent", &url, "GONE/USD"),
        key("venue_market_unlisted", "wss://gone.example/v2", &quoted),
        // A symbol a connection still quotes is left to its feed, and other alerts are not per-connection.
        key("venue_symbol_silent", &url, &quoted),
        format!("venue_feed_down{{feed={url},venue=kraken}}"),
        "feed_source_unconnected{market=1,venue=alpaca}".to_owned(),
        "market_no_price{market=1}".to_owned(),
    ];
    let lines = capture(|| resolve_dropped(&feeds, &restored));
    let resolved: Vec<_> = lines.iter().map(|line| (line.key(), line.severity)).collect();
    assert_eq!(resolved, restored[..3].iter().map(|key| (key.clone(), None::<Severity>)).collect::<Vec<_>>());
    // With no venue connections every per-connection episode is dropped.
    feeds.provider = FeedProvider::Mock;
    assert_eq!(capture(|| resolve_dropped(&feeds, &restored)).len(), 4);
}
