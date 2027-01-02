//! This module folds a member's marks while the member follows another holder.
//!
//! The member holds no enclave key while it follows, so it cannot write the cache's authenticated rows. The fold
//! instead combines the replica's mark changes into OHLC buckets at each resolution, in the same form as the cache
//! stores them. The buckets are merged into the cache once the member's node starts from the replica.
//!
//! A replica built from a daily snapshot applies no command before the snapshot's checkpoint. Its fold therefore
//! holds no mark from before that checkpoint. The member's earlier marks come from two other sources, which the
//! catch-up imports before it merges the fold:
//!
//! - the cache that the member's earlier turn left, when there was one;
//! - the provider history that the member fetched while it followed.
//!
//! Each resolution stores only what `[history.marks]` retains for it, pruned as the marks arrive. A member that follows
//! for weeks therefore holds what the cache would. The fold holds about 100 bytes for each market and second at the 1s
//! resolution, which comes to about 17 MB for each market over the default 48 hours. Each coarser resolution holds
//! about the same for each of its buckets. No raw sample is stored.
//!
//! This module does not write the cache. `marks::store::catch_up` merges the folded buckets once the member's node
//! starts.

use std::collections::BTreeMap;

use engine_core::Fixed;
use engine_core::types::{MarketId, Millis};

use super::follow::Staged;
use super::{Resolution, Retentions};

/// One folded bucket, with its market, resolution and window start, and its open, high, low and close.
pub(crate) type Folded = (MarketId, Resolution, Millis, [Fixed; 4]);

/// The folded buckets of each resolution, keyed by window start and market.
#[derive(Debug)]
pub(crate) struct MarkFold {
    retentions: Retentions,
    buckets: [BTreeMap<(Millis, MarketId), [Fixed; 4]>; 4],
    newest: Option<Millis>,
    /// The history that a following member fetched from the provider, which the cache seeds once it can write.
    staged: Staged,
}

impl Default for MarkFold {
    /// Returns an empty fold under the default retentions.
    fn default() -> Self {
        Self::new(Retentions::defaults())
    }
}

impl MarkFold {
    /// Returns an empty fold that stores each resolution for its retention in `retentions`.
    pub(crate) fn new(retentions: Retentions) -> Self {
        Self { retentions, buckets: Default::default(), newest: None, staged: Staged::default() }
    }

    /// Folds `mark`, `market`'s mark at the sequencer's timestamp `ts`, into its bucket at every resolution. The fold
    /// merges the mark in the same way as the cache merges a sample. In an existing bucket, the open is unchanged, the
    /// high and low widen, and the close becomes the mark. A bucket's first mark sets its open, high, low and close.
    /// The function then drops the buckets that fall outside each resolution's retention, counted back from the newest
    /// mark, in the same way as the cache prunes. Marks arrive in the order of their commands' seqs, which also orders
    /// their timestamps.
    pub(crate) fn sample(&mut self, market: MarketId, ts: Millis, mark: Fixed) {
        let newest = self.newest.map_or(ts, |newest| newest.max(ts));
        self.newest = Some(newest);
        for resolution in Resolution::ALL {
            let buckets = &mut self.buckets[resolution as usize];
            buckets
                .entry((resolution.bucket(ts), market))
                .and_modify(|[_, high, low, close]| {
                    *high = (*high).max(mark);
                    *low = (*low).min(mark);
                    *close = mark;
                })
                .or_insert([mark; 4]);
            if let Some(retention) = self.retentions.of_resolution(resolution) {
                let horizon = newest.saturating_sub(retention);
                while buckets.first_key_value().is_some_and(|((bucket, _), _)| *bucket < horizon) {
                    buckets.pop_first();
                }
            }
        }
    }

    /// Forgets every folded mark, and leaves the retentions and the staged history in place. A replica rebuilt from the
    /// start of the copy folds its marks again, and folds none of a tail that it dropped.
    pub(crate) fn restart(&mut self) {
        (self.buckets, self.newest) = Default::default();
    }

    /// Holds `staged`, the provider history a following member fetched, beside the folded marks.
    pub(crate) fn stage(&mut self, staged: Staged) {
        self.staged = staged;
    }

    /// Returns the staged provider history, and leaves none behind.
    pub(crate) fn take_staged(&mut self) -> Staged {
        std::mem::take(&mut self.staged)
    }

    /// Returns every folded bucket, oldest first within each resolution, and the newest mark's time. Returns `None`
    /// when nothing was folded.
    pub(crate) fn into_buckets(self) -> Option<(Vec<Folded>, Millis)> {
        let newest = self.newest?;
        let buckets = Resolution::ALL
            .into_iter()
            .zip(self.buckets)
            .flat_map(|(resolution, buckets)| {
                buckets.into_iter().map(move |((bucket, market), marks)| (market, resolution, bucket, marks))
            })
            .collect();
        Some((buckets, newest))
    }
}

#[cfg(test)]
mod tests;
