//! The leaf writes a root takes, read out as keys and value hashes for a micro-step's witness (`witness`): every leaf
//! the engine encodes, which the witness's part of the tree must hold, and the leaves a unit changed, which the step
//! writes into it. The writes for a unit always include the remaining-state leaf. They include the custody state leaf
//! in protocol version `V119` and later. They include the exit terms leaf only when the unit changes the exit terms.
//! The step works out the exit terms after the unit from the exit terms before it, which the witness gives
//! (`witness::terms`).

use std::collections::BTreeMap;

use alloy_primitives::B256;

use crate::Fixed;
use crate::engine::Engine;
use crate::merkle::state::Touched;
use crate::merkle::tree::LeafUpdate;
use crate::merkle::{
    custody_state_key, deposit_key, exit_terms_hash, exit_terms_key, globals_key, held_deposit_key, json_hash,
    pending_deposit_key,
};
use crate::types::AccountId;
use crate::witness::terms::TermsBefore;

/// The leaves a unit changed, as writes, and the leaves whose presence decides the deposit leaves it wrote.
pub(crate) struct Changes {
    pub(crate) writes: Vec<(B256, Option<B256>)>,
    /// The leaf keys that the witness must prove present or absent, because they decide the held and pending deposit
    /// leaves that the unit wrote:
    /// - the receipt of each changed pending or held deposit, since whether the receipt is recorded, and its payer,
    ///   decide that deposit's leaf;
    /// - in `ProtocolVersion::DEPOSIT_RECEIPTS_FROM` and later, the held and the pending deposit at each changed
    ///   receipt's reference, since the root writes their leaves again (`Engine::deposit_leaf_references`).
    pub(crate) to_decide: Vec<B256>,
}

/// What a unit changed that a step cannot write from its witness alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unwritten {
    /// A pending markout the witness left out of the queue, which a markout put in ahead of it moved.
    Markout(u64),
    /// Custody state in protocol versions up to `V118`, whose exit terms read every receipt the root holds.
    Custody,
    /// The count leaf of an account the witness does not give.
    Counts(AccountId),
}

impl Engine {
    /// Every leaf the engine encodes but the exit terms and its markets' leaves, which a witness gives with its markets
    /// (`witness::markets`), by key, as a root over it alone would hold them. The notes' market leaf is marked at
    /// `notes_mark` where given, the mark the witness gives for it, which binds that mark to the root.
    /// Error cases:
    /// - two entries the engine holds write one key, as a position at the senior notes' market beside a note holding,
    ///   so that one would hide the other from the root
    pub(crate) fn witness_leaves(&self, notes_mark: Option<Fixed>) -> Result<BTreeMap<B256, B256>, B256> {
        let mut every = self.every_key();
        every.markets.clear();
        let mut leaves = BTreeMap::new();
        let mut written = std::collections::BTreeSet::new();
        for (key, value) in self.witness_writes(&every, notes_mark) {
            if !written.insert(key) {
                return Err(key);
            }
            if let Some(value) = value {
                leaves.insert(key, value);
            }
        }
        Ok(leaves)
    }

    /// Returns the leaves that the unit that just ran changed, as writes, and clears the record of what changed.
    ///
    /// When `notes_mark` is given, the notes' market leaf is marked at it. The step passes the witness's mark only when
    /// the unit left every input of a note's value unchanged. Otherwise the leaf is marked at a note's value after the
    /// unit. The writes include the exit terms after the unit when they differ from the terms before it, `terms`. That
    /// applies in protocol version `V119` and later. It also returns the leaves that the caller requires the witness to
    /// prove present or absent (`Changes::to_decide`). These are the receipts of the changed pending and held deposits.
    /// In `ProtocolVersion::DEPOSIT_RECEIPTS_FROM` and later, they also include the held and pending deposits at each
    /// changed receipt's reference.
    /// Error cases:
    /// - a changed count leaf of an account `given` does not hold, which counts what the witness does not give
    /// - a changed pending markout the witness left out
    /// - in protocol versions up to `V118`, a change to custody state: a receipt, a legacy credit or a pending or held
    ///   deposit
    pub(crate) fn witness_changes(
        &mut self,
        given: impl Fn(AccountId) -> bool,
        terms: Option<&TermsBefore>,
        notes_mark: Option<Fixed>,
    ) -> Result<Changes, Unwritten> {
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
        if custody && self.custody_indexes.is_none() {
            return Err(Unwritten::Custody);
        }
        let mut writes = self.witness_writes(&touched, notes_mark);
        if let Some(before) = terms {
            let after = before.after(self, &touched.pending, &touched.holds);
            if after != *before.terms() {
                writes.push((exit_terms_key(), Some(exit_terms_hash(&after))));
            }
        }
        let mut to_decide: Vec<B256> =
            touched.pending.iter().chain(&touched.holds).map(|reference| deposit_key(reference)).collect();
        if self.protocol_version.checks_deposit_receipts() {
            to_decide.extend(
                touched
                    .deposits
                    .iter()
                    .flat_map(|reference| [held_deposit_key(reference), pending_deposit_key(reference)]),
            );
        }
        Ok(Changes { writes, to_decide })
    }

    /// The writes a root takes for `touched`, with the remaining-state leaf, from `V119` the custody state leaf, and
    /// the notes' market leaf. In protocol version `V123` and later, they include each part with a leaf of its own that
    /// the witness gives. A listing notice's leaf is written only with its market's bounds leaf, which the root writes
    /// when the unit records a change to the market's bounds.
    fn witness_writes(&self, touched: &Touched, notes_mark: Option<Fixed>) -> Vec<(B256, Option<B256>)> {
        let mut updates: Vec<LeafUpdate> = self.leaf_updates(touched);
        updates.push(LeafUpdate::hashed(globals_key(), Some(json_hash(&self.globals()))));
        if let Some(hash) = self.custody_state_hash() {
            updates.push(LeafUpdate::hashed(custody_state_key(), Some(hash)));
        }
        updates.extend(self.request_budgets_update());
        updates.extend(self.notes_market_update(notes_mark));
        updates.extend(self.lodged_updates(&self.lodged_held).0);
        updates.into_iter().map(|update| (update.key, update.value_hash)).collect()
    }

    /// Whether the queue's markout at `index` is at a place the witness left out.
    fn elided_markout(&self, index: u64) -> bool {
        let position = index.checked_sub(self.markout_base).and_then(|at| usize::try_from(at).ok());
        position.is_some_and(|at| self.markouts.left_out(at))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::{AccessReject, HeldDeposit, receipt_access_deposit};
    use crate::deposits::{DepositBeneficiary, DepositReceipt, DepositStatus, RecordedDeposit};
    use crate::protocol::ProtocolVersion;

    /// A receipt of the vault's deposit 0 to one trader.
    fn receipt() -> DepositReceipt {
        DepositReceipt {
            block: 1,
            block_hash: B256::repeat_byte(1),
            tx_hash: B256::repeat_byte(2),
            log_index: 0,
            transaction_deposit_index: 0,
            deposit_id: 0,
            beneficiary: DepositBeneficiary::Trader { account: AccountId([1; 20]) },
            amount: Fixed::from_int(10),
            event: None,
        }
    }

    #[test]
    fn a_changed_pending_or_held_deposit_names_its_receipt_for_the_step_to_decide() {
        let deposit = receipt_access_deposit(&receipt(), None);
        let mut engine = Engine::new();
        engine.custody_indexes = Some(Box::default());
        engine.pending_deposits.insert("pending".into(), deposit.clone());
        engine.held_deposits.insert("held".into(), HeldDeposit { deposit, reason: AccessReject::PayerMissing });
        let changes = engine.witness_changes(|_| true, None, None).expect("a custody change writes in V119 and later");
        assert_eq!(changes.to_decide, [deposit_key("pending"), deposit_key("held")]);
        assert!(changes.writes.iter().any(|(key, _)| *key == crate::merkle::pending_deposit_key("pending")));
    }

    #[test]
    fn a_changed_receipt_writes_the_held_and_pending_deposits_at_its_reference_in_the_rules_version() {
        // A held and a pending deposit at the receipt's reference, whose leaves read the receipt recorded there.
        let receipt = receipt();
        let reference = receipt.reference();
        let deposit = receipt_access_deposit(&receipt, None);
        let deposit_leaves = [held_deposit_key(&reference), pending_deposit_key(&reference)];
        for (version, rewritten) in
            [(ProtocolVersion::DEPOSIT_RECEIPTS_FROM, true), (ProtocolVersion::BEFORE_DEPOSIT_RECEIPTS, false)]
        {
            let mut engine = Engine::new();
            engine.protocol_version = version;
            engine.custody_indexes = Some(Box::default());
            engine.pending_deposits.insert(reference.clone(), deposit.clone());
            engine.held_deposits.insert(
                reference.clone(),
                HeldDeposit { deposit: deposit.clone(), reason: AccessReject::PayerMissing },
            );
            engine.witness_changes(|_| true, None, None).expect("the deposits write");
            let recorded = RecordedDeposit {
                receipt: receipt.clone(),
                status: DepositStatus::Unfinalised,
                updated_at_seq: 1,
                uncredited: None,
                payer: None,
            };
            engine.deposits.insert(reference.clone(), recorded);
            let changes = engine.witness_changes(|_| true, None, None).expect("the receipt writes");
            let written: Vec<B256> = changes.writes.iter().map(|(key, _)| *key).collect();
            assert!(written.contains(&deposit_key(&reference)), "{version:?}");
            for key in deposit_leaves {
                assert_eq!(written.contains(&key), rewritten, "{version:?}");
                assert_eq!(changes.to_decide.contains(&key), rewritten, "{version:?}");
            }
        }
    }
}
