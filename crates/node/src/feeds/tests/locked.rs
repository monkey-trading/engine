//! A locked book, bid equal to ask, is priced from a consolidated feed and refused from any other;
//! a crossed book is refused everywhere.

use std::collections::BTreeMap;

use crate::config::Venue;
use crate::feeds::kraken;
use crate::feeds::tests::fake::{
    WAIT, accept, fast, kraken_book, listen, next_alert, next_prices, quote, send, spawn_feed,
};
use crate::feeds::venue::{Book, Instrument, to_quote};

#[test]
fn a_consolidated_feed_prices_a_locked_book_and_refuses_a_crossed_one() {
    const NOW: i64 = 1_792_489_875_714;
    let markets = BTreeMap::from([("AAPL".to_owned(), Instrument { market: 1, contract: None })]);
    let book = |bid: &str, ask: &str| Book {
        symbol: "AAPL".into(),
        bid: bid.parse().unwrap(),
        ask: ask.parse().unwrap(),
        ts: NOW,
    };
    for venue in [Venue::Alpaca, Venue::Massive] {
        let locked = to_quote(venue, true, &markets, book("137.64", "137.64"), NOW);
        assert_eq!(locked, Ok(("AAPL".to_owned(), quote(venue, "137.64", NOW))));
        let err = to_quote(venue, true, &markets, book("137.65", "137.64"), NOW).unwrap_err();
        assert!(err.contains("crossed"), "{err}");
    }
    // The same locked book is refused where one venue's own book shows it.
    let err = to_quote(Venue::Massive, false, &markets, book("137.64", "137.64"), NOW).unwrap_err();
    assert!(err.contains("locked"), "{err}");
}

#[tokio::test]
async fn a_kraken_book_with_equal_sides_is_refused_and_resubscribed() {
    let (_guard, mut alerts) = crate::test_support::capture_alerts();
    let (listener, url) = listen().await;
    let (mut rx, _feed) = spawn_feed(Venue::Kraken, &url, &[(1, "BTC/USD")], fast(WAIT));

    let (mut locked, _) = accept(&listener).await;
    send(&mut locked, &[kraken_book("BTC/USD", "100", "100", 1_500)]).await;
    let alert = next_alert(&mut alerts).await;
    assert_eq!((alert["alert"].as_str(), alert["venue"].as_str()), ("venue_message_refused", "kraken"));
    assert!(alert["message"].contains("locked"), "{alert:?}");

    // A fresh subscription brings a fresh snapshot, and only its top is sequenced.
    let (mut second, subscription) = accept(&listener).await;
    assert_eq!(subscription, kraken::subscriptions(&["BTC/USD"])[0]);
    send(&mut second, &[kraken_book("BTC/USD", "100", "102", 2_000)]).await;
    assert_eq!(next_prices(&mut rx).await, (1, vec![quote(Venue::Kraken, "101", 2_000)]));
}
