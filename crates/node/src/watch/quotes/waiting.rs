//! The quotes read from the copy whose windows have not yet closed, keyed by when they fall due, so a quote stamped far
//! ahead waits alone and holds back no other. Under any one rule set a quote's window ends a fixed span after its time,
//! so the quotes fall due in the order of their times, then of their seqs. The engine refuses a quote stamped more than
//! `MAX_QUOTE_LEAD_MS` past its command's time, or before the epoch, so no such quote waits: it is reported unchecked
//! at once. The queue holds at most a cap of quotes, past which the soonest due is let go unchecked. The read of the copy
//! holds the quotes that wait for its scan of the copy's listings in one of its own (`tail`).

use std::collections::BTreeMap;

use engine_core::price::MAX_QUOTE_LEAD_MS;
use engine_core::types::{AssetClass, Millis};

use crate::watch::quotes::tail::Logged;

/// The most quotes that wait, each a few hundred bytes, so the queue stays within a few hundred megabytes.
pub(crate) const MAX_WAITING: usize = 1_000_000;

/// A quote waiting for its window to close, with its market's asset class at its seq.
pub(crate) type Pending = (Logged, Option<AssetClass>);

/// The waiting quotes.
#[derive(Debug)]
pub(crate) struct Waiting {
    cap: usize,
    /// By the quote's time, its seq and the order the copy holds it in.
    quotes: BTreeMap<(Millis, u64, u64), Pending>,
    next: u64,
}

impl Default for Waiting {
    fn default() -> Self {
        Self::with_cap(MAX_WAITING)
    }
}

impl Waiting {
    /// An empty queue of at most `cap` quotes.
    pub(crate) fn with_cap(cap: usize) -> Self {
        Self { cap, quotes: BTreeMap::new(), next: 0 }
    }

    /// Whether the engine refuses `logged` for its time: before the epoch, or more than `MAX_QUOTE_LEAD_MS` past its
    /// command's.
    pub(crate) fn refuses(logged: &Logged) -> bool {
        logged.quote.ts < 0 || logged.quote.ts > logged.stamp.saturating_add(MAX_QUOTE_LEAD_MS)
    }

    /// Takes `pending`, and gives back the soonest due when the queue is past its cap.
    pub(crate) fn push(&mut self, pending: Pending) -> Option<Pending> {
        self.quotes.insert((pending.0.quote.ts, pending.0.seq, self.next), pending);
        self.next += 1;
        (self.quotes.len() > self.cap).then(|| self.quotes.pop_first().expect("a queue past its cap").1)
    }

    /// Takes out, soonest due first, every quote whose time `due` says is due.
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

    /// How many quotes wait.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.quotes.len()
    }
}
