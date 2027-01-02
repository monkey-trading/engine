//! This module holds the watcher's own record of the books that each source showed. A logged quote is checked against
//! this record.
//!
//! The watcher judges each quote that the trading server logged against what the venue showed around the quote's time.
//! The record holds the books that the watcher's own venue connections read. A series is one source's quotes for one
//! market and, for a futures market, one contract. The record stores each series in two forms:
//!
//! - the lowest and the highest mid read in each second of venue time, for the configured retention
//!   (`quotes.retention`);
//! - each book at its exact venue time, for the last ten minutes.
//!
//! # Reading a window
//!
//! A logged quote is compared with the range that the record holds within the quote's window. The range holds only
//! books that the connection read within the window, so the range is never wider than what the source showed there. A
//! book read before the window does not count, because the connection may have dropped since then and missed a move.
//! While the exact books cover the window, the range comes from them, and the record also gives the book at the quote's
//! time. Otherwise, only the seconds wholly within the window count, and the record gives no book at the quote's time.
//!
//! The feeds send a quiet venue's book again at each answered ping, for `MAX_BOOK_SILENCE` (5 s) after the book was
//! read (`feeds::venue::standing`). The record stores every book it is given, including a repeated mid. A book
//! therefore reaches a window that starts within those 5 s. A series that stays quiet for longer holds no book in a
//! later window, and its quotes there count as unchecked. The venue published nothing in that window either, so no vote
//! could find those quotes outside.
//!
//! The book at any time is the latest book given at or before that time, whatever order the books arrive in. Books can
//! arrive out of order because two connections can feed one series, and one connection may deliver a book behind a
//! later one. Coinbase's two connections, for example, quote as one source.
//!
//! The record does not judge a quote. The module `check` compares a quote with the range that the record gives.

use std::collections::{BTreeMap, BTreeSet};

use engine_core::fixed::Fixed;
use engine_core::types::{MarketId, Millis};

use crate::vote::sources::Window;

/// The span behind a series' newest book, ten minutes, in which the record stores each book at its exact time. When
/// the retention is shorter, the retention sets the span instead.
const EXACT_MS: Millis = 600_000;
/// The most books a series stores at their exact times, 131,072. Past this limit, the oldest books are dropped, and a
/// window that they covered falls back to its seconds. A feed sends each symbol at most one book every 10 ms after a
/// burst of eight. Two connections at that pace for `EXACT_MS` therefore stay within the limit. At about 80 bytes a
/// book, a series stores at most about 10 MiB.
const MAX_BOOKS: usize = 1 << 17;
/// One second of venue time, in milliseconds.
const SECOND_MS: Millis = 1_000;

/// One source's quotes for one market and, for a futures market, one contract. A logged quote is looked up in the
/// record under this key.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct SeriesKey {
    /// The venue's name, as the quote carries it.
    pub source: String,
    pub market: MarketId,
    pub contract: Option<String>,
}

/// One second of a series, holding the lowest and the highest mid read in that second.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bucket {
    lo: Fixed,
    hi: Fixed,
}

/// The books read at one venue time. `last` is the last of them, which stands as the book from that time on. `lo` and
/// `hi` are the lowest and the highest of them. Every book read at that time counts in a window's range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Book {
    last: Fixed,
    lo: Fixed,
    hi: Fixed,
}

/// One series, stored as its seconds for the retention and as its books at their exact times for the last `EXACT_MS`.
#[derive(Debug, Default)]
struct Series {
    buckets: BTreeMap<i64, Bucket>,
    /// Each mid read, by venue time, for the last `EXACT_MS`, with at most `MAX_BOOKS` entries. The map also stores the
    /// newest book from before that span. The book at any time from the first entry on is then the latest entry at or
    /// before that time, however late a book arrived. A second with no entry is one in which the connection read
    /// nothing.
    ///
    /// A repeated mid is stored too. Otherwise, a book that arrives later with an earlier time would stand in the
    /// repeat's place. Every mid read at one time is stored, in that time's range.
    books: BTreeMap<Millis, Book>,
    /// Whether the record has dropped any of the series' books. Until it has, `books` holds every book the series read.
    pruned: bool,
}

/// What the record holds of a series within a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Seen {
    /// The lowest and the highest book that the connection read within the window, with both ends of the window
    /// included. They come from the books at their exact times while the record holds them. Otherwise, they come from
    /// the seconds wholly within the window. The range is therefore never wider than the window's books. A book read
    /// before the window does not count.
    pub lo: Fixed,
    pub hi: Fixed,
    /// The book that the source showed at the quote's time, which is the latest book read within the window at or
    /// before that time. It is `None` when no book was read within the window at or before that time. It is also `None`
    /// when the record holds only the window's seconds, which cannot say which book stood at that time.
    pub at: Option<Fixed>,
}

/// Every series that the watcher records. Each series holds seconds no older than the retention behind its newest
/// quote.
#[derive(Debug)]
pub(crate) struct Record {
    retention: Millis,
    /// The series that the connections quote, whether or not a quote of them has arrived yet.
    declared: BTreeSet<SeriesKey>,
    series: BTreeMap<SeriesKey, Series>,
}

impl Series {
    /// Returns what the series' exact books hold within `window`, including the book at `at`. When `at` falls outside
    /// the window, it is clamped into the window first.
    ///
    /// Returns `None` when the exact books may not hold every book of the window. That is the case when the series
    /// stores no book. It is also the case when the record has dropped books and its oldest stored book is later than
    /// the window's start. Returns `Some(None)` when the window is empty or holds no book.
    fn exact(&self, window: Window, at: Millis) -> Option<Option<Seen>> {
        let (first, _) = self.books.first_key_value()?;
        if self.pruned && *first > window.from {
            return None;
        }
        if window.from > window.to {
            return Some(None);
        }
        let mut books = self.books.range(window.from..=window.to).map(|(_, book)| *book);
        let Some(earliest) = books.next() else { return Some(None) };
        let (lo, hi) = books.fold((earliest.lo, earliest.hi), |(lo, hi), book| (lo.min(book.lo), hi.max(book.hi)));
        let book = self.books.range(window.from..=at.clamp(window.from, window.to)).next_back();
        Some(Some(Seen { lo, hi, at: book.map(|(_, book)| book.last) }))
    }

    /// Returns what the series' seconds wholly within `window` hold, with no book at the quote's time. Returns `None`
    /// when the window holds no whole second with a book.
    fn seconds(&self, window: Window) -> Option<Seen> {
        // A second that runs past either end of the window may hold a book from outside the window. Such a second
        // therefore does not count.
        let from = window.from.saturating_add(SECOND_MS - 1).div_euclid(SECOND_MS);
        let to = window.to.saturating_add(1).div_euclid(SECOND_MS).saturating_sub(1);
        if from > to {
            return None;
        }
        let mut buckets = self.buckets.range(from..=to).map(|(_, bucket)| bucket);
        let first = buckets.next()?;
        let (lo, hi) = buckets.fold((first.lo, first.hi), |(lo, hi), bucket| (lo.min(bucket.lo), hi.max(bucket.hi)));
        Some(Seen { lo, hi, at: None })
    }
}

impl Record {
    /// Returns an empty record that stores `retention` milliseconds of each series.
    pub(crate) fn new(retention: Millis) -> Self {
        Self { retention, declared: BTreeSet::new(), series: BTreeMap::new() }
    }

    /// Declares `key` as a series that a connection quotes. A logged quote of the series is then checked, rather than
    /// reported as unrecorded.
    pub(crate) fn declare(&mut self, key: SeriesKey) {
        self.declared.insert(key);
    }

    /// Returns every series that a connection quotes.
    pub(crate) fn declared(&self) -> impl Iterator<Item = &SeriesKey> {
        self.declared.iter()
    }

    /// Returns whether a connection quotes `key`.
    pub(crate) fn records(&self, key: &SeriesKey) -> bool {
        self.declared.contains(key)
    }

    /// Returns whether a connection quotes a series of `market`.
    pub(crate) fn declares(&self, market: MarketId) -> bool {
        self.declared.iter().any(|key| key.market == market)
    }

    /// Stores `mid`, read for `key` at venue time `ts`. Then drops the seconds that fall outside the retention, and the
    /// exact books that fall outside `EXACT_MS` or past `MAX_BOOKS`.
    pub(crate) fn insert(&mut self, key: &SeriesKey, mid: Fixed, ts: Millis) {
        let series = self.series.entry(key.clone()).or_default();
        let second = ts.div_euclid(SECOND_MS);
        series
            .buckets
            .entry(second)
            .and_modify(|bucket| *bucket = Bucket { lo: bucket.lo.min(mid), hi: bucket.hi.max(mid) })
            .or_insert(Bucket { lo: mid, hi: mid });
        let newest = *series.buckets.keys().next_back().expect("a second was just taken");
        let oldest = newest.saturating_sub(self.retention.div_euclid(SECOND_MS));
        while series.buckets.first_key_value().is_some_and(|(second, _)| *second < oldest) {
            series.buckets.pop_first();
        }
        series
            .books
            .entry(ts)
            .and_modify(|book| *book = Book { last: mid, lo: book.lo.min(mid), hi: book.hi.max(mid) })
            .or_insert(Book { last: mid, lo: mid, hi: mid });
        let span = EXACT_MS.min(self.retention);
        let cutoff = series.books.keys().next_back().expect("a book was just taken").saturating_sub(span);
        while series.books.keys().nth(1).is_some_and(|ts| *ts <= cutoff) || series.books.len() > MAX_BOOKS {
            series.books.pop_first();
            series.pruned = true;
        }
    }

    /// Returns the venue time at the end of the newest second in which `key` holds a quote. Returns `None` before any
    /// quote.
    #[cfg(test)]
    pub(crate) fn latest(&self, key: &SeriesKey) -> Option<Millis> {
        let second = *self.series.get(key)?.buckets.keys().next_back()?;
        Some(second.saturating_mul(SECOND_MS).saturating_add(SECOND_MS - 1))
    }

    /// Returns what `key` holds within `window`, including the book at `at`. The result comes from the series' exact
    /// books when they hold every book of the window. Otherwise, it comes from the seconds wholly within the window,
    /// with no book at `at`. Returns `None` when the connection read nothing that the record can place in the window.
    pub(crate) fn seen(&self, key: &SeriesKey, window: Window, at: Millis) -> Option<Seen> {
        let series = self.series.get(key)?;
        series.exact(window, at).unwrap_or_else(|| series.seconds(window))
    }
}

#[cfg(test)]
mod tests;
