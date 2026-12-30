//! The leaf writes a root takes, read out as keys and value hashes for a micro-step's witness (`witness`): every leaf
//! the engine encodes, which the witness's part of the tree must hold, and the leaves a unit changed, which the step
//! writes into it. The exit terms are not among them: a step carries their leaf forward (`witness`). From `V119` the
//! custody state leaf is, as the remaining-state leaf is.

use std::collections::BTreeMap;

use alloy_primitives::B256;

use crate::engine::Engine;
use crate::merkle::state::Touched;
use crate::merkle::tree::LeafUpdate;
use crate::merkle::{custody_state_key, globals_key, json_hash};
use crate::types::AccountId;

/// What a unit changed that a step cannot write from its witness alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unwritten {
    /// A pending markout the witness left out of the queue, which a markout put in ahead of it moved.
    Markout(u64),
    /// Custody state: before `V119` its exit terms read every receipt the root holds, and from it a step cannot yet
    /// show that the custody indexes' entries it walks are all there are.
    Custody,
    /// The count leaf of an account the witness does not give.
    Counts(AccountId),
}

impl Engine {
    /// Every leaf the engine encodes but the exit terms and its markets' leaves, which a witness gives with its markets
    /// (`witness::markets`), by key, as a root over it alone would hold them.
    /// Error cases:
    /// - two entries the engine holds write one key, as a position at the senior notes' market beside a note holding,
    ///   so that one would hide the other from the root
    pub(crate) fn witness_leaves(&self) -> Result<BTreeMap<B256, B256>, B256> {
        let mut every = self.every_key();
        every.markets.clear();
        let mut leaves = BTreeMap::new();
        let mut written = std::collections::BTreeSet::new();
        for (key, value) in self.witness_writes(&every) {
            if !written.insert(key) {
                return Err(key);
            }
            if let Some(value) = value {
                leaves.insert(key, value);
            }
        }
        Ok(leaves)
    }

    /// The leaves the unit just run changed, as writes, clearing the record of what changed.
    /// Error cases:
    /// - a changed count leaf of an account `given` does not hold, which counts what the witness does not give
    /// - a changed pending markout the witness left out
    /// - a change to custody state: a receipt, a legacy credit, or from `V119` the receipt coverage or a legacy count,
    ///   though not the withdrawal queue's tickets and head
    pub(crate) fn witness_changes(
        &mut self,
        given: impl Fn(AccountId) -> bool,
    ) -> Result<Vec<(B256, Option<B256>)>, Unwritten> {
        let touched = self.take_touched();
        if let Some(account) = touched.changed.counts.iter().copied().find(|account| !given(*account)) {
            return Err(Unwritten::Counts(account));
        }
        if let Some(index) = touched.changed.markouts.iter().copied().find(|index| self.elided_markout(*index)) {
            return Err(Unwritten::Markout(index));
        }
        let custody = !touched.deposits.is_empty()
            || !touched.deposit_transactions.is_empty()
            || !touched.legacy_deposits.is_empty()
            || !touched.holds.is_empty()
            || !touched.pending.is_empty()
            || touched.custody.changes_coverage();
        if custody {
            return Err(Unwritten::Custody);
        }
        Ok(self.witness_writes(&touched))
    }

    /// The writes a root takes for `touched`, with the remaining-state leaf, from `V119` the custody state leaf, and
    /// the notes' market leaf.
    fn witness_writes(&self, touched: &Touched) -> Vec<(B256, Option<B256>)> {
        let mut updates: Vec<LeafUpdate> = self.leaf_updates(touched);
        updates.push(LeafUpdate::hashed(globals_key(), Some(json_hash(&self.globals()))));
        if let Some(hash) = self.custody_state_hash() {
            updates.push(LeafUpdate::hashed(custody_state_key(), Some(hash)));
        }
        updates.extend(self.request_budgets_update());
        updates.extend(self.notes_market_update());
        updates.into_iter().map(|update| (update.key, update.value_hash)).collect()
    }

    /// Whether the queue's markout at `index` is a place the witness left empty.
    fn elided_markout(&self, index: u64) -> bool {
        let position = index.checked_sub(self.markout_base).and_then(|at| usize::try_from(at).ok());
        position.and_then(|at| (*self.markouts).get(at)).is_some_and(|markout| markout.elided)
    }
}
