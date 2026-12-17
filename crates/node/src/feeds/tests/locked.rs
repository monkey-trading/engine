//! A locked book, bid equal to ask, is priced from a consolidated feed and refused from any other;
//! a crossed book is refused everywhere.

use std::collections::BTreeMap;

use crate::config::Venue;
use crate::feeds::tests::fake::quote;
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
