//! A finalised frontier's advance: from `V121`, while the vault is counted, its counter first passes each deposit id
//! the frontier passes (`inputs::vault`), kept in the advance until the frontier is recorded, so an id it cannot count
//! refuses the advance before anything changes; then each live receipt it covers leaves those above the frontier;
//! then the dispatch forgets each missing run and recorded principal the new base settles and refreshes the exit terms
//! (`custody_indexes::refresh`). From `V119`, with the custody indexes committed (`custody_indexes`), a micro-step
//! counts one id or covers one receipt a unit (`machine`); before it the derived coverage, rebuilt from every receipt
//! between units, takes the advance in one.

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use crate::deposits::CustodyCheckpoint;
use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::inputs::{InputCounter, InputSource, admits_vault_count};
use crate::machine::Progress;

/// A frontier's advance under way: from `V121`, while the vault is counted, the vault's counter over the deposit ids
/// counted so far, whose count is the next id, until it reaches the frontier's deposit count; then the receipts at or
/// below the frontier covered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FrontierAdvance {
    pub(crate) checkpoint: CustodyCheckpoint,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) vault: Option<InputCounter>,
}

impl Engine {
    /// Records the finalised frontier `checkpoint`, or refuses it with `AdminRejected` unless it may advance
    /// (`frontier_advances_to`: deposit finality is on, the frontier does not move back and no receipt at or below its
    /// block is still unfinalised). While the vault is counted
    /// (from `V121`) it first counts each deposit id below the frontier's deposit count, refusing the frontier if an
    /// id cannot be counted, then covers the receipts at or below its block. `walk` keeps the advance between units:
    /// when `stepping`, one id counted or one receipt covered is a unit. Done once the frontier is recorded or refused.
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
            *walk = Some(FrontierAdvance { checkpoint, vault: self.input_counter(InputSource::Vault) });
        }
        let advance = walk.as_mut().expect("started above");
        // Only the committed coverage keeps between units what an advance under way has taken.
        let stepping = stepping && self.custody_indexes.is_some();
        // The counter passes every id before a receipt is covered, so an id it cannot count changes nothing.
        while let Some(vault) = advance.vault.filter(|vault| vault.count < checkpoint.deposit_count) {
            match self.count_vault_deposit(vault, &checkpoint) {
                Ok(counted) => advance.vault = Some(counted),
                Err(reason) => {
                    events.push(Event::AdminRejected { reason });
                    return Progress::Done(());
                }
            }
            if stepping {
                return Progress::More;
            }
        }
        let seq = self.last_seq.expect("custody frontiers are sequenced");
        while self.coverage_mut().cover_next(checkpoint.block, seq) {
            if stepping {
                return Progress::More;
            }
        }
        self.custody_checkpoint = Some(checkpoint);
        self.set_vault_counter(walk.and_then(|advance| advance.vault));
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
    /// with committed indexes no build is filling, and the vault's counter it carries one the counter's counting to
    /// the frontier's deposit count leaves, while the vault is counted (`inputs::admits_vault_count`).
    pub(crate) fn admits_frontier_advance(&self, advance: &FrontierAdvance, checkpoint: CustodyCheckpoint) -> bool {
        let Some(custody) = self.custody_indexes.as_ref().filter(|custody| custody.build.is_none()) else {
            return false;
        };
        let counted = match (self.input_counter(InputSource::Vault), advance.vault) {
            (None, None) => true,
            (Some(from), Some(vault)) => admits_vault_count(from, vault, checkpoint.deposit_count),
            _ => false,
        };
        advance.checkpoint == checkpoint
            && counted
            && self.frontier_moves_to(checkpoint, custody.coverage.pending.first().map(String::as_str))
    }
}
