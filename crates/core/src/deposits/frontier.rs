//! A finalised frontier's advance: each live receipt it covers leaves those above the frontier, then the dispatch
//! forgets each missing run and recorded principal the new base settles and refreshes the exit terms
//! (`custody_indexes::refresh`). From `V119`, with the custody indexes committed (`custody_indexes`), a micro-step
//! covers one receipt a unit (`machine`); before it the derived coverage, rebuilt from every receipt between units,
//! takes the advance in one.

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use crate::deposits::CustodyCheckpoint;
use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::machine::Progress;

/// A frontier's advance under way, covering the receipts at or below it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FrontierAdvance {
    pub(crate) checkpoint: CustodyCheckpoint,
}

impl Engine {
    /// Records the finalised frontier `checkpoint` once every receipt below it has settled, the advance kept in `walk`:
    /// from `V119` one covered receipt a unit when `stepping`. Done once the frontier is recorded.
    pub(crate) fn advance_frontier(
        &mut self,
        checkpoint: CustodyCheckpoint,
        walk: &mut Option<FrontierAdvance>,
        events: &mut Events,
        stepping: bool,
    ) -> Progress<()> {
        if walk.is_none() {
            if !self.frontier_advances_to(checkpoint) {
                events.push(Event::AdminRejected { reason: "invalid custody finalised frontier".into() });
                return Progress::Done(());
            }
            *walk = Some(FrontierAdvance { checkpoint });
        }
        // Only the committed coverage keeps between units what an advance under way has taken.
        let stepping = stepping && self.custody_indexes.is_some();
        let seq = self.last_seq.expect("custody frontiers are sequenced");
        while self.coverage_mut().cover_next(checkpoint.block, seq) {
            if stepping {
                return Progress::More;
            }
        }
        self.custody_checkpoint = Some(checkpoint);
        // The dispatch forgets what lies below the new base and refreshes the exit terms (`Engine::refresh_terms`).
        self.note_terms_stale();
        Progress::Done(())
    }

    /// Whether the finalised frontier may advance to `checkpoint`: deposit finality is active, it names a block and
    /// its hash, it moves on from the last frontier, and no receipt at or below its block is still unfinalised.
    fn frontier_advances_to(&mut self, checkpoint: CustodyCheckpoint) -> bool {
        let first_pending = self.coverage_now().pending.first().cloned();
        self.frontier_moves_to(checkpoint, first_pending.as_deref())
    }

    /// `frontier_advances_to`, `first_pending` the first unfinalised receipt's reference.
    fn frontier_moves_to(&self, checkpoint: CustodyCheckpoint, first_pending: Option<&str>) -> bool {
        let pending_below = first_pending.is_some_and(|reference| {
            self.deposits.get(reference).expect("indexed receipt exists").receipt.block <= checkpoint.block
        });
        self.deposit_finality_enabled()
            && checkpoint.block != u64::MAX
            && checkpoint.block_hash != B256::ZERO
            && self.custody_checkpoint.is_none_or(|old| {
                checkpoint.block >= old.block
                    && checkpoint.deposit_count >= old.deposit_count
                    && (checkpoint.block != old.block || checkpoint == old)
            })
            && !pending_below
    }

    /// Whether an advance under way can go on here: its frontier is the command's and still one it may advance to,
    /// with committed indexes no build is filling.
    pub(crate) fn admits_frontier_advance(&self, advance: &FrontierAdvance, checkpoint: CustodyCheckpoint) -> bool {
        let Some(custody) = self.custody_indexes.as_ref().filter(|custody| custody.build.is_none()) else {
            return false;
        };
        advance.checkpoint == checkpoint
            && self.frontier_moves_to(checkpoint, custody.coverage.pending.first().map(String::as_str))
    }
}
