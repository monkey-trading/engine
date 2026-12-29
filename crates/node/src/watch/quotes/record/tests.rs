use super::*;

fn key() -> SeriesKey {
    SeriesKey { source: "coinbase".into(), market: 1, contract: None }
}

fn mid(text: &str) -> Fixed {
    text.parse().unwrap()
}

#[test]
fn a_window_holds_the_range_of_its_seconds_and_the_book_at_a_time() {
    let mut record = Record::new(3_600_000);
    record.declare(key());
    for (ts, price) in [(10_100, "100"), (10_900, "102"), (11_500, "99"), (13_200, "101"), (20_000, "150")] {
        record.insert(&key(), mid(price), ts);
    }
    let seen = record.seen(&key(), Window { from: 10_000, to: 13_999 }, 11_700).unwrap();
    assert_eq!((seen.lo, seen.hi, seen.seconds), (mid("99"), mid("102"), 3));
    assert_eq!(seen.at, Some(mid("99")), "the last mid of the quote's second");
    let seen = record.seen(&key(), Window { from: 10_000, to: 13_999 }, 12_500).unwrap();
    assert_eq!(seen.at, Some(mid("99")), "a second with no quote shows the latest one before it");
    assert_eq!(record.seen(&key(), Window { from: 14_000, to: 19_999 }, 15_000), None, "no quote in the window");
    assert_eq!(record.latest(&key()), Some(20_999));
}

#[test]
fn a_series_keeps_its_retention_behind_its_newest_quote() {
    let mut record = Record::new(10_000);
    for ts in [0, 5_000, 20_000] {
        record.insert(&key(), mid("100"), ts);
    }
    assert_eq!(record.seen(&key(), Window { from: 0, to: 9_999 }, 0), None, "older than ten seconds behind");
    assert!(record.seen(&key(), Window { from: 10_000, to: 20_999 }, 20_000).is_some());
}

#[test]
fn only_a_declared_series_is_recorded() {
    let mut record = Record::new(10_000);
    let other = SeriesKey { contract: Some("ESZ6".into()), ..key() };
    record.declare(key());
    assert!(record.records(&key()) && !record.records(&other));
}
