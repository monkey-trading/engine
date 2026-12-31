//! The watcher's own record of each source's books: every quote its venue connections read, kept as the least and
//! greatest mid in each second of venue time for as long as the retention says, and, for the last ten minutes, as each
//! book at its exact time. A logged quote is compared with the range this record holds around its time, which holds only
//! books the connection read within its window, so it is never wider than what the source showed there: a book read
//! before the window does not stand in it, since the connection may have dropped since and missed a move; past the
//! exact books, only the seconds wholly within the window count, and the record names no book at the quote's time. The
//! feeds send a quiet venue's book again at each answered ping for `MAX_BOOK_SILENCE` (5 s) after it was read
//! (`feeds::venue::standing`), and the record keeps every book it is given, a repeated mid included, so the book
//! reaches a window that starts within that span. A series quiet past it holds no book in a later window, and its
//! quotes there count unchecked: the venue published nothing there either, so no vote could find them outside. The book
//! at any time is the latest given at or before it, whatever order the books come in, as two connections can feed one
//! series (Coinbase's two quote as one source), and one may come in behind a later one.

use std::collections::{BTreeMap, BTreeSet};

use engine_core::fixed::Fixed;
use engine_core::types::{MarketId, Millis};

use crate::vote::sources::Window;

/// How far behind a series' newest quote the record keeps each book at its exact time, within the retention.
const EXACT_MS: Millis = 600_000;
/// The most books a series keeps at their exact times: past it, the oldest go, and windows they covered fall back to
/// their seconds. A feed sends each symbol at most one book every 10 ms after a burst of eight, so two connections at
/// that pace for `EXACT_MS` stay within it, at about 80 bytes a book, or 10 MiB a series at most.
const MAX_BOOKS: usize = 1 << 17;
/// A second of venue time.
const SECOND_MS: Millis = 1_000;

/// One source's quotes for one market and, for a futures market, one contract: the key a logged quote is found under.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct SeriesKey {
    /// The venue's name, as the quote carries it.
    pub source: String,
    pub market: MarketId,
    pub contract: Option<String>,
}

/// One second of a series: the least and greatest mid read in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bucket {
    lo: Fixed,
    hi: Fixed,
}

/// The books read at one venue time: the last, which stands from then, and the least and greatest of them, which all
/// count in a window's range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Book {
    last: Fixed,
    lo: Fixed,
    hi: Fixed,
}

/// One series: its seconds for the retention, and its books at their exact times for the last `EXACT_MS`.
#[derive(Debug, Default)]
struct Series {
    buckets: BTreeMap<i64, Bucket>,
    /// Each mid read, by venue time, for the last `EXACT_MS` and the one before, at most `MAX_BOOKS`: so the book at
    /// any time from the first is the latest at or before it, however late a book came in, and a second with no entry
    /// is one the connection read nothing in. A repeated mid is kept too, as a book that comes in later at an earlier
    /// time would otherwise stand in its place, and so is every mid read at one time, in its range.
    books: BTreeMap<Millis, Book>,
    /// Whether books older than the first were let go: until they are, the books hold every one the series read.
    pruned: bool,
}

/// What the record holds of a series within a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Seen {
    /// The least and greatest book the connection read within the window, both ends included: each book at its exact
    /// time while the record holds them, and otherwise the seconds wholly within it, so narrower than the window's
    /// books at worst. A book read before the window does not count.
    pub lo: Fixed,
    pub hi: Fixed,
    /// The book the source showed at the quote's time: the latest read within the window at or before it; none when the
    /// window holds none, or the record holds only the window's seconds, which cannot say which book stood then.
    pub at: Option<Fixed>,
}

/// Every series the watcher records, each a run of seconds no older than the retention behind its newest quote.
#[derive(Debug)]
pub(crate) struct Record {
    retention: Millis,
    /// The series the connections quote, whether or not any quote has come yet.
    declared: BTreeSet<SeriesKey>,
    series: BTreeMap<SeriesKey, Series>,
}

impl Series {
    /// What the series' exact books read within `window` hold of it and at `at`; none unless they hold every book of the
    /// window.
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

    /// What the series' seconds wholly within `window` hold of it, with no book at the quote's time; none when the
    /// window holds no whole second with a book.
    fn seconds(&self, window: Window) -> Option<Seen> {
        // A second that runs past either end of the window may hold a book from outside it, so it does not count.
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
    /// An empty record that keeps `retention` milliseconds of each series.
    pub(crate) fn new(retention: Millis) -> Self {
        Self { retention, declared: BTreeSet::new(), series: BTreeMap::new() }
    }

    /// Declares `key` a series a connection quotes, so a logged quote of it is checked, not reported unrecorded.
    pub(crate) fn declare(&mut self, key: SeriesKey) {
        self.declared.insert(key);
    }

    /// Every series a connection quotes.
    pub(crate) fn declared(&self) -> impl Iterator<Item = &SeriesKey> {
        self.declared.iter()
    }

    /// Whether a connection quotes `key`.
    pub(crate) fn records(&self, key: &SeriesKey) -> bool {
        self.declared.contains(key)
    }

    /// Whether a connection quotes a series of `market`.
    pub(crate) fn declares(&self, market: MarketId) -> bool {
        self.declared.iter().any(|key| key.market == market)
    }

    /// Takes `mid`, read for `key` at venue time `ts`, and drops what the series holds past its retention.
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

    /// The venue time of the newest second `key` holds a quote in, at its end; none before any quote.
    #[cfg(test)]
    pub(crate) fn latest(&self, key: &SeriesKey) -> Option<Millis> {
        let second = *self.series.get(key)?.buckets.keys().next_back()?;
        Some(second.saturating_mul(SECOND_MS).saturating_add(SECOND_MS - 1))
    }

    /// What `key` holds within `window`, the book at `at` included: from its exact books when they hold every book of
    /// the window, and otherwise from the seconds wholly within it, with no book at `at`; none when the connection read
    /// nothing the record can place in the window.
    pub(crate) fn seen(&self, key: &SeriesKey, window: Window, at: Millis) -> Option<Seen> {
        let series = self.series.get(key)?;
        series.exact(window, at).unwrap_or_else(|| series.seconds(window))
    }
}

#[cfg(test)]
mod tests;
