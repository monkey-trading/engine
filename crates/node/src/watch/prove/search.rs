//! A search of the chain's blocks, newest first, a few windows a poll, for the transaction that posted a checkpoint or
//! a head the watcher must read once the walk has passed its block: from the agreed block at the search's start back to
//! the vault's first block, then from the latest again after `RETRY_AFTER`.

use tokio::time::Instant;

use crate::watch::prove::RETRY_AFTER;

/// The most windows one poll reads.
const WINDOWS_PER_POLL: usize = 16;

/// How far back a search has gone.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Search {
    /// The last block of the next window to read, none once the search is done until it starts again.
    next: Option<u64>,
    /// When the search, once done, starts again.
    again: Option<Instant>,
    /// When the search last paged that it found nothing or could not read, and the signer epoch it paged under.
    paged: Option<(Instant, u64)>,
}

impl Search {
    /// A search that starts at the next poll.
    pub(crate) fn new() -> Self {
        Self { next: None, again: None, paged: None }
    }

    /// The windows of `range` blocks to read this poll, newest first, from `latest` back to `floor`: none while a
    /// finished search waits to start again.
    pub(crate) fn windows(&mut self, latest: u64, floor: u64, range: u64) -> Vec<(u64, u64)> {
        if self.again.is_some_and(|again| Instant::now() < again) {
            return Vec::new();
        }
        let mut top = self.next.take().unwrap_or(latest);
        let mut windows = Vec::new();
        while windows.len() < WINDOWS_PER_POLL && top >= floor {
            let from = top.saturating_sub(range - 1).max(floor);
            windows.push((from, top));
            if from == floor {
                break;
            }
            top = from - 1;
        }
        match windows.last() {
            Some((from, _)) if *from > floor => (self.next, self.again) = (Some(from - 1), None),
            _ => (self.next, self.again) = (None, Some(Instant::now() + RETRY_AFTER)),
        }
        windows
    }
}

impl Search {
    /// Reads from the window ending at `top` again at the next poll, as a read of it failed.
    pub(crate) fn resume(&mut self, top: u64) {
        (self.next, self.again) = (Some(top), None);
    }

    /// Whether a read of one known place is due: at once, then once every `RETRY_AFTER`.
    pub(crate) fn due(&mut self) -> bool {
        if self.again.is_some_and(|again| Instant::now() < again) {
            return false;
        }
        self.again = Some(Instant::now() + RETRY_AFTER);
        true
    }

    /// Returns whether a page under signer epoch `epoch` that the search found nothing or could not read is due. One
    /// is due at once, then once every `RETRY_AFTER`. A page that is due is recorded under `epoch`.
    pub(crate) fn page_due(&mut self, epoch: u64) -> bool {
        if self.paged.is_some_and(|(at, _)| at.elapsed() < RETRY_AFTER) {
            return false;
        }
        self.paged = Some((Instant::now(), epoch));
        true
    }

    /// Returns whether the search has paged.
    pub(crate) fn has_paged(&self) -> bool {
        self.paged.is_some()
    }

    /// Returns the signer epoch that the search last paged under, if it has paged.
    pub(crate) fn paged_under(&self) -> Option<u64> {
        self.paged.map(|(_, epoch)| epoch)
    }

    /// Whether the search has read back to its floor and waits to start again.
    pub(crate) fn finished(&self) -> bool {
        self.next.is_none() && self.again.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_reads_back_to_the_floor_a_few_windows_a_poll_then_waits_to_start_again() {
        let mut search = Search::new();
        let first = search.windows(1_000, 0, 10);
        assert_eq!((first.len(), first[0], first[15]), (16, (991, 1_000), (841, 850)));
        assert_eq!(search.windows(5_000, 0, 10)[0], (831, 840), "it goes on where it stopped, not from the latest");
        let mut short = Search::new();
        assert_eq!(short.windows(25, 5, 10), [(16, 25), (6, 15), (5, 5)], "the floor bounds the last window");
        assert!(short.windows(25, 5, 10).is_empty(), "a finished search waits before it starts again");
        short.resume(15);
        assert_eq!(short.windows(25, 5, 10), [(6, 15), (5, 5)], "a window whose read failed is read again");
    }
}
