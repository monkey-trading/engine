//! This module holds the queue of quotes read from the copy whose windows have not yet closed.
//!
//! The queue keys each quote by when it falls due. A quote stamped far ahead therefore waits alone, and holds back no
//! other quote. Under any one rule set, a quote's window ends a fixed span after the quote's time. The quotes therefore
//! fall due in the order of their times, and then of their seqs.
//!
//! The engine rejects a quote stamped more than `MAX_QUOTE_LEAD_MS` past its command's time. It also rejects a quote
//! stamped before the epoch. No such quote waits in the queue. The checker reports it as unchecked at once.
//!
//! The queue holds at most `MAX_WAITING` quotes, one million. Past that cap, the soonest due quote is let go
//! unchecked.
//!
//! The read of the copy (`tail`) holds the quotes that wait for its scan of the copy's listings in a queue of its own.

use std::collections::BTreeMap;

use engine_core::price::MAX_QUOTE_LEAD_MS;
use engine_core::types::{AssetClass, Millis};

use crate::watch::quotes::tail::Logged;

/// The most quotes that wait, one million. Each quote takes a few hundred bytes, so the queue stays within a few
/// hundred megabytes.
pub(crate) const MAX_WAITING: usize = 1_000_000;

/// A quote waiting for its window to close, with its market's asset class at its seq.
pub(crate) type Pending = (Logged, Option<AssetClass>);

/// The waiting quotes.
#[derive(Debug)]
pub(crate) struct Waiting {
    cap: usize,
    /// The waiting quotes, keyed by the quote's time, its seq, and the order in which the copy holds it.
    quotes: BTreeMap<(Millis, u64, u64), Pending>,
    next: u64,
}

impl Default for Waiting {
    fn default() -> Self {
        Self::with_cap(MAX_WAITING)
    }
}

impl Waiting {
    /// Returns an empty queue of at most `cap` quotes.
    pub(crate) fn with_cap(cap: usize) -> Self {
        Self { cap, quotes: BTreeMap::new(), next: 0 }
    }

    /// Returns whether the engine rejects `logged` for its time. The engine rejects a quote stamped before the epoch,
    /// or more than `MAX_QUOTE_LEAD_MS` past its command's time.
    pub(crate) fn refuses(logged: &Logged) -> bool {
        logged.quote.ts < 0 || logged.quote.ts > logged.stamp.saturating_add(MAX_QUOTE_LEAD_MS)
    }

    /// Adds `pending` to the queue. Returns the soonest due quote, removed, when the queue is past its cap.
    pub(crate) fn push(&mut self, pending: Pending) -> Option<Pending> {
        self.quotes.insert((pending.0.quote.ts, pending.0.seq, self.next), pending);
        self.next += 1;
        (self.quotes.len() > self.cap).then(|| self.quotes.pop_first().expect("a queue past its cap").1)
    }

    /// Removes and returns every quote whose time `due` says is due, soonest due first.
    pub(crate) fn take_due(&mut self, due: impl Fn(Millis) -> bool) -> Vec<Pending> {
        let mut taken = Vec::new();
        while let Some(entry) = self.quotes.first_entry() {
            if !due(entry.key().0) {
                break;
            }
            taken.push(entry.remove());
        }
        taken
    }

    /// Returns how many quotes wait.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.quotes.len()
    }
}
