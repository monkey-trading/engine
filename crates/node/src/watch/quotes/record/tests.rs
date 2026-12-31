use super::*;

fn key() -> SeriesKey {
    SeriesKey { source: "coinbase".into(), market: 1, contract: None }
}

fn mid(text: &str) -> Fixed {
    text.parse().unwrap()
}

/// A record of `books`, each a mid read at a venue time, of `key()`.
fn record_of(retention: Millis, books: &[(Millis, &str)]) -> Record {
    let mut record = Record::new(retention);
    record.declare(key());
    for (ts, price) in books {
        record.insert(&key(), mid(price), *ts);
    }
    record
}

#[test]
fn a_recent_window_holds_exactly_the_books_shown_within_it_and_the_book_before_a_time() {
    let books = [(10_100, "100"), (10_900, "102"), (11_500, "99"), (13_200, "101"), (20_000, "150")];
    let record = record_of(3_600_000, &books);
    let window = Window { from: 10_100, to: 13_999 };
    let seen = record.seen(&key(), window, 11_700).unwrap();
    assert_eq!((seen.lo, seen.hi), (mid("99"), mid("102")));
    assert_eq!(seen.at, Some(mid("99")), "the latest book at or before the quote's time");
    let seen = record.seen(&key(), window, 10_850).unwrap();
    assert_eq!(seen.at, Some(mid("100")), "not the book that came later in the quote's second");
    assert_eq!(record.seen(&key(), Window { from: 15_000, to: 19_999 }, 15_000), None, "nothing read in the window");
}

#[test]
fn a_book_just_outside_either_edge_of_a_window_is_not_in_its_range() {
    // The window of a quote at 100.500 s runs from 70.500 s to 130.500 s: books at 70.400 s and 130.900 s lie outside
    // it, though both lie in the window's edge seconds, and books at either end lie inside it.
    let books = [(69_000, "98"), (70_400, "97"), (70_600, "100"), (100_500, "100"), (130_500, "100"), (130_900, "101")];
    let record = record_of(3_600_000, &books);
    let seen = record.seen(&key(), Window { from: 70_500, to: 130_500 }, 100_500).unwrap();
    assert_eq!((seen.lo, seen.hi), (mid("100"), mid("100")), "neither 97 nor 101 counts");
    let seen = record.seen(&key(), Window { from: 70_400, to: 130_900 }, 100_500).unwrap();
    assert_eq!((seen.lo, seen.hi), (mid("97"), mid("101")), "a book read at either end counts");
}

#[test]
fn a_book_read_just_before_a_window_does_not_stand_in_it() {
    // The connection read 100 at 70.400 s, dropped, and read 101 from 70.600 s on, so it missed the move to 101 that
    // came before the window from 70.500 s: what it read within the window is 101 alone, and a forged 100 lies outside.
    let books: Vec<(Millis, &str)> =
        std::iter::once((70_400, "100")).chain((0..60).map(|n| (70_600 + n * 1_000, "101"))).collect();
    let record = record_of(3_600_000, &books);
    let seen = record.seen(&key(), Window { from: 70_500, to: 130_500 }, 100_500).unwrap();
    assert_eq!((seen.lo, seen.hi, seen.at), (mid("101"), mid("101"), Some(mid("101"))));
    let seen = record.seen(&key(), Window { from: 70_500, to: 70_550 }, 70_520);
    assert_eq!(seen, None, "a window the connection read nothing in holds nothing, not the book before it");
}

#[test]
fn a_book_read_long_before_a_window_does_not_stand_in_it() {
    // The connection read 90 and then nothing until 101 well inside the window: 90 is not what the source showed.
    let record = record_of(3_600_000, &[(10_000, "90"), (50_000, "101")]);
    let seen = record.seen(&key(), Window { from: 40_000, to: 60_000 }, 45_000).unwrap();
    assert_eq!((seen.lo, seen.hi), (mid("101"), mid("101")));
    assert_eq!(seen.at, None, "no book read before the quote's time in the window");
}

#[test]
fn a_quiet_book_still_holds_its_mid_in_every_second_read() {
    let books: Vec<(Millis, &str)> = (0..30).map(|n| (n * 400, "100")).collect();
    let record = record_of(3_600_000, &books);
    let seen = record.seen(&key(), Window { from: 5_000, to: 6_000 }, 5_500).unwrap();
    assert_eq!((seen.lo, seen.hi, seen.at), (mid("100"), mid("100"), Some(mid("100"))));
}

#[test]
fn the_book_at_a_time_is_the_latest_given_at_or_before_it_whatever_order_the_books_come_in() {
    // 100 at a second's start and again half a second later, then 101 from 250 ms in, come in behind them: at 800 ms
    // the book is still the repeated 100.
    let record = record_of(3_600_000, &[(10_000, "100"), (10_500, "100"), (10_250, "101")]);
    let seen = record.seen(&key(), Window { from: 10_000, to: 10_900 }, 10_800).unwrap();
    assert_eq!((seen.lo, seen.hi, seen.at), (mid("100"), mid("101"), Some(mid("100"))));
    assert_eq!(record.seen(&key(), Window { from: 10_000, to: 10_900 }, 10_300).unwrap().at, Some(mid("101")));
}

#[test]
fn every_mid_read_at_one_time_counts_in_a_windows_range_and_the_last_stands_from_then() {
    let record = record_of(3_600_000, &[(10_000, "100"), (10_000, "101"), (10_500, "101")]);
    let seen = record.seen(&key(), Window { from: 10_000, to: 10_900 }, 10_200).unwrap();
    assert_eq!((seen.lo, seen.hi, seen.at), (mid("100"), mid("101"), Some(mid("101"))));
}

#[test]
fn a_series_past_its_most_books_lets_its_oldest_go_and_answers_from_their_seconds() {
    let books: Vec<(Millis, &str)> =
        (0..=MAX_BOOKS as Millis).map(|n| (n, if n == 0 { "99" } else { "100" })).collect();
    let record = record_of(3_600_000, &books);
    let series = &record.series[&key()];
    assert_eq!((series.books.len(), series.pruned), (MAX_BOOKS, true));
    let seen = record.seen(&key(), Window { from: 0, to: 999 }, 500).unwrap();
    assert_eq!((seen.lo, seen.hi, seen.at), (mid("99"), mid("100"), None), "the first second, from its bucket");
}

#[test]
fn an_older_window_falls_back_to_the_seconds_wholly_within_it_with_no_book_at_the_quotes_time() {
    // Eleven minutes of books later, the exact books no longer reach back to the window, so its seconds answer.
    let mut books = vec![(10_100, "100"), (10_900, "102"), (11_500, "99"), (13_200, "101")];
    books.push((700_000, "150"));
    let record = record_of(3_600_000, &books);
    let seen = record.seen(&key(), Window { from: 10_500, to: 13_999 }, 11_700).unwrap();
    assert_eq!((seen.lo, seen.hi), (mid("99"), mid("101")), "the second of 10.100 s runs past the window's start");
    assert_eq!(seen.at, None, "the seconds cannot say which book stood at the quote's time");
    let seen = record.seen(&key(), Window { from: 10_000, to: 13_999 }, 10_500).unwrap();
    assert_eq!((seen.lo, seen.hi), (mid("99"), mid("102")), "a window from 10 s holds the whole of its second");
    assert_eq!(record.seen(&key(), Window { from: 10_500, to: 11_400 }, 11_000), None, "no whole second within it");
}

#[test]
fn an_older_window_is_never_wider_than_the_books_shown_within_it() {
    // The window of a quote at 100.500 s runs from 70.500 s to 130.500 s, and the source showed 100 throughout it, but
    // 97 at 70.400 s and 101 at 130.900 s, inside the window's edge seconds. Once the exact books have gone, neither edge
    // second counts, so a forged quote of 101 or 97 lies outside the record and goes on to the published history.
    let books = [(70_400, "97"), (100_500, "100"), (130_200, "100"), (130_900, "101"), (900_000, "150")];
    let record = record_of(3_600_000, &books);
    let seen = record.seen(&key(), Window { from: 70_500, to: 130_500 }, 100_500).unwrap();
    assert_eq!((seen.lo, seen.hi, seen.at), (mid("100"), mid("100"), None));
}

#[test]
fn a_series_keeps_its_retention_behind_its_newest_quote() {
    let record = record_of(10_000, &[(0, "100"), (5_000, "100"), (20_000, "100")]);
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
