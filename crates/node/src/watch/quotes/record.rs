//! The watcher's own record of each source's books: every quote its venue connections read, kept as the least, greatest
//! and last mid in each second of venue time, for as long as the retention says. A logged quote is compared with the
//! range this record holds around its time.

use std::collections::{BTreeMap, BTreeSet};

use engine_core::fixed::Fixed;
use engine_core::types::{MarketId, Millis};

use crate::vote::sources::Window;

/// One source's quotes for one market and, for a futures market, one contract: the key a logged quote is found under.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct SeriesKey {
    /// The venue's name, as the quote carries it.
    pub source: String,
    pub market: MarketId,
    pub contract: Option<String>,
}

/// One second of a series: the least, greatest and last mid read in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bucket {
    lo: Fixed,
    hi: Fixed,
    last: Fixed,
}

/// What the record holds of a series within a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Seen {
    /// The least and greatest mid read in the window's seconds, whole seconds included at either end.
    pub lo: Fixed,
    pub hi: Fixed,
    /// The last mid read in the second of `at`, or the latest second before it within the window: the book the
    /// source showed at that time.
    pub at: Option<Fixed>,
    /// How many seconds of the window held a quote.
    pub seconds: usize,
}

/// Every series the watcher records, each a run of seconds no older than the retention behind its newest quote.
#[derive(Debug)]
pub(crate) struct Record {
    retention: Millis,
    /// The series the connections quote, whether or not any quote has come yet.
    declared: BTreeSet<SeriesKey>,
    series: BTreeMap<SeriesKey, BTreeMap<i64, Bucket>>,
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

    /// Whether a connection quotes `key`.
    pub(crate) fn records(&self, key: &SeriesKey) -> bool {
        self.declared.contains(key)
    }

    /// Takes `mid`, read for `key` at venue time `ts`, and drops the seconds of the series past its retention.
    pub(crate) fn insert(&mut self, key: &SeriesKey, mid: Fixed, ts: Millis) {
        let second = ts.div_euclid(1_000);
        let buckets = self.series.entry(key.clone()).or_default();
        buckets
            .entry(second)
            .and_modify(|bucket| *bucket = Bucket { lo: bucket.lo.min(mid), hi: bucket.hi.max(mid), last: mid })
            .or_insert(Bucket { lo: mid, hi: mid, last: mid });
        let newest = *buckets.keys().next_back().expect("a second was just taken");
        let oldest = newest.saturating_sub(self.retention.div_euclid(1_000));
        while buckets.first_key_value().is_some_and(|(second, _)| *second < oldest) {
            buckets.pop_first();
        }
    }

    /// The venue time of the newest second `key` holds a quote in, at its end; none before any quote.
    pub(crate) fn latest(&self, key: &SeriesKey) -> Option<Millis> {
        let second = *self.series.get(key)?.keys().next_back()?;
        Some(second.saturating_mul(1_000).saturating_add(999))
    }

    /// What `key` holds within `window`, the book at `at` included; none when no second of the window holds a quote.
    pub(crate) fn seen(&self, key: &SeriesKey, window: Window, at: Millis) -> Option<Seen> {
        let buckets = self.series.get(key)?;
        let (from, to) = (window.from.div_euclid(1_000), window.to.div_euclid(1_000));
        let mut seen: Option<Seen> = None;
        for bucket in buckets.range(from..=to).map(|(_, bucket)| bucket) {
            seen = Some(match seen {
                None => Seen { lo: bucket.lo, hi: bucket.hi, at: None, seconds: 1 },
                Some(seen) => {
                    Seen { lo: seen.lo.min(bucket.lo), hi: seen.hi.max(bucket.hi), seconds: seen.seconds + 1, ..seen }
                }
            });
        }
        let at_second = at.div_euclid(1_000).clamp(from, to);
        let book = buckets.range(from..=at_second).next_back().map(|(_, bucket)| bucket.last);
        seen.map(|seen| Seen { at: book, ..seen })
    }
}

#[cfg(test)]
mod tests;
