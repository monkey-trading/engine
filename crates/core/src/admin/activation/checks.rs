//! The steps an activation checks before it changes anything: deposit finality's preconditions, the version and the
//! keys it needs, the parameters and listings as it leaves them, from `V26` the terminal holds, and the payout capacity
//! and total staked it will put in force; then the custody finality activation's lock of the legacy credits.
//!
//! An activation from protocol version `V123` or earlier to `V124` or later also checks the references of the held
//! and pending deposits.
//!
//! An activation that crosses `ProtocolVersion::DEPOSIT_RECEIPTS_FROM` also checks that a recorded receipt backs a held
//! or pending deposit, in either of these cases:
//! - the log requires custody receipts for deposits;
//! - a receipt is recorded under the deposit's reference.

use crate::admin::activation::{Member, Migration, MigrationStep, StepFlow, activation_command};
use crate::command::{AdminCommand, Command};
use crate::deposits::{DepositStatus, legacy_chain_reference};
use crate::engine::Engine;
use crate::merkle::QUEUED_SEQ_BYTES;
use crate::protocol::ProtocolVersion;

/// Why deposit finality refuses to start, or a custody finality activation to apply.
const LEGACY_LEDGER: &str = "custody finality activation requires the verified legacy credit ledger";

impl Engine {
    /// Runs one unit of a check step.
    pub(super) fn check_step(&mut self, migration: &mut Migration, cmd: &Command) -> StepFlow {
        let custody = matches!(activation_command(cmd), Some(AdminCommand::ActivateCustodyFinality { .. }));
        match migration.step {
            MigrationStep::LegacyCredits => self.legacy_credits(migration, custody),
            MigrationStep::Checks => refused_or_next(self.activation_checks(migration.to)),
            MigrationStep::TerminalHolds => self.terminal_holds(migration),
            MigrationStep::TerminalConflicts => self.terminal_conflicts(migration),
            MigrationStep::EightByteHolds => self.eight_byte_references(migration, false),
            MigrationStep::EightBytePending => self.eight_byte_references(migration, true),
            MigrationStep::UnbackedHolds => self.unbacked_deposits(migration, false),
            MigrationStep::UnbackedPending => self.unbacked_deposits(migration, true),
            MigrationStep::DistributionCash => refused_or_next(self.distribution_cash(migration)),
            MigrationStep::StakedTotal => self.staked_total(migration),
            MigrationStep::LegacyLocks => match activation_command(cmd) {
                Some(AdminCommand::ActivateCustodyFinality { legacy_deposits, .. }) => {
                    refused_or_next(self.lock_legacy_deposits(legacy_deposits))
                }
                _ => StepFlow::Next,
            },
            _ => unreachable!("a check step"),
        }
    }

    /// Refuses a custody finality activation that starts no deposit finality, and an activation that starts it with
    /// a legacy credit recorded, which only the custody finality activation verifies: the credited references are
    /// walked for one, one a unit.
    fn legacy_credits(&self, migration: &mut Migration, custody: bool) -> StepFlow {
        let starts_finality = migration.to.supports_deposit_finality() && !self.deposit_finality_enabled();
        if custody && !starts_finality {
            return StepFlow::Refused(LEGACY_LEDGER.into());
        }
        if !starts_finality || custody {
            return StepFlow::Next;
        }
        match self.credited_refs.next_after(migration.reference()) {
            None => StepFlow::Next,
            Some(reference) if legacy_chain_reference(reference).is_some() => StepFlow::Refused(LEGACY_LEDGER.into()),
            Some(reference) => {
                migration.member = Some(Member::Reference(reference.clone()));
                StepFlow::More
            }
        }
    }

    /// The checks on the version and on what it needs: newer than the one in force, client auth recorded for `V3`,
    /// the operator for `V8`, its ML-DSA-65 key id for `V108`, and the parameters and listings as the activation
    /// leaves them.
    /// Error cases:
    /// - each of `Engine::admin`'s for `ActivateProtocol` but the terminal holds and the payout capacity
    fn activation_checks(&self, version: ProtocolVersion) -> Result<(), String> {
        if version <= self.protocol_version {
            return Err(format!("protocol {version:?} is not newer than {:?}", self.protocol_version));
        }
        if version >= ProtocolVersion::V3 && self.client_auth.is_none() {
            return Err(format!("protocol {version:?} needs client auth recorded first"));
        }
        if version >= ProtocolVersion::V8 && self.operator.is_none() {
            return Err(format!("protocol {version:?} needs the operator recorded first"));
        }
        if version >= ProtocolVersion::V108 && self.operator.is_some_and(|operator| operator.pq_key_id.is_none()) {
            return Err(format!("protocol {version:?} needs the operator's ML-DSA-65 key id recorded first"));
        }
        self.check_activation_closing_spread(version)?;
        if version >= ProtocolVersion::V11
            && let Some(params) = &self.params
        {
            params.check_notional_weighting()?;
        }
        self.check_close_spread_activation(version)?;
        self.check_volume_tier_activation(version)
    }

    /// From `V26`, notes the transaction of each receipt under a terminal hold, one receipt a unit.
    fn terminal_holds(&self, migration: &mut Migration) -> StepFlow {
        if !migration.crosses(ProtocolVersion::V26) {
            return StepFlow::Next;
        }
        let Some((reference, recorded)) = self.deposits.next_after(migration.reference()) else {
            return StepFlow::Next;
        };
        if recorded.uncredited.is_some_and(|hold| hold.reason.holds_deposit()) {
            migration.carried.held.insert(recorded.receipt.transaction_reference());
        }
        migration.member = Some(Member::Reference(reference.clone()));
        StepFlow::More
    }

    /// Reads the next deposit after the walk's cursor. It reads one deposit in each unit. When `pending` is false, it
    /// reads the held deposits. When `pending` is true, it reads the pending deposits. It does nothing unless the
    /// activation is from protocol version `V123` or earlier to `V124` or later. It rejects the activation at a deposit
    /// whose reference is `QUEUED_SEQ_BYTES` long.
    ///
    /// In `V124` and later, no held deposit has such a reference, because its leaf key could be a queued withdrawal's
    /// (`bounds::input`). No pending deposit has one either. A pending deposit with such a reference leaves the pending
    /// deposits only through a `RetryDepositScreening` command. In protocol version `V124` and later, that command is
    /// rejected for an eight-byte reference. The deposit would therefore stay pending permanently. A log that has such
    /// a deposit needs a fresh start rather than a guessed repair.
    fn eight_byte_references(&self, migration: &mut Migration, pending: bool) -> StepFlow {
        if !migration.crosses(ProtocolVersion::V124) {
            return StepFlow::Next;
        }
        let next = if pending {
            self.pending_deposits.next_after(migration.reference()).map(|(reference, _)| reference)
        } else {
            self.held_deposits.next_after(migration.reference()).map(|(reference, _)| reference)
        };
        let Some(reference) = next else { return StepFlow::Next };
        // A held or pending deposit's leaf binds its receipt, where one backs it. A step rebuilds the leaf of each
        // deposit its witness gives and checks it against the leaf the state root commits. The witness therefore needs
        // the receipt beside the deposit. The unit reads the receipt so that the witness gives it.
        self.deposits.get(reference);
        if reference.len() == QUEUED_SEQ_BYTES {
            let kind = if pending { "pending" } else { "held" };
            return StepFlow::Refused(format!(
                "a {kind} deposit's custody reference is {QUEUED_SEQ_BYTES} bytes, the length of a queued withdrawal's seq"
            ));
        }
        migration.member = Some(Member::Reference(reference.clone()));
        StepFlow::More
    }

    /// Reads the next deposit after the walk's cursor. It reads one deposit in each unit. When `pending` is false, it
    /// reads the held deposits. When `pending` is true, it reads the pending deposits. It does nothing unless the
    /// activation crosses `ProtocolVersion::DEPOSIT_RECEIPTS_FROM`. It rejects the activation at a deposit that no
    /// recorded receipt backs (`Engine::receipt_backs`), in either of these cases:
    /// - the log records `RequireDepositReceipts`;
    /// - a receipt is recorded under the deposit's reference.
    ///
    /// On a log that records `RequireDepositReceipts`, a recorded receipt backs every held and pending deposit in
    /// `ProtocolVersion::DEPOSIT_RECEIPTS_FROM` and later versions (`deposits::receipts_required`). Any other deposit
    /// carries a reference that no deposit the vault received backs. If it stayed held, the vault's exit would set its
    /// amount aside permanently. If it stayed pending, it could never be credited, but the exit would also set its
    /// amount aside. A log that has such a deposit needs the owner's decision rather than a guessed repair.
    ///
    /// On any log, a held or pending deposit under a receipt's reference that the receipt does not back is not the
    /// receipt's deposit. A command that carries its own reference recorded the deposit. Its leaf still reads the
    /// receipt under its reference, which is another deposit's. Such a log also needs the owner's decision.
    fn unbacked_deposits(&self, migration: &mut Migration, pending: bool) -> StepFlow {
        if !migration.crosses(ProtocolVersion::DEPOSIT_RECEIPTS_FROM) {
            return StepFlow::Next;
        }
        let next = if pending {
            self.pending_deposits.next_after(migration.reference())
        } else {
            self.held_deposits.next_after(migration.reference()).map(|(reference, held)| (reference, &held.deposit))
        };
        let Some((reference, deposit)) = next else { return StepFlow::Next };
        // `receipt_backs` reads the deposit's receipt, so the step's witness carries the receipt beside the deposit.
        if !self.receipt_backs(reference, deposit, !pending) {
            let kind = if pending { "pending" } else { "held" };
            if self.deposit_receipts_required {
                return StepFlow::Refused(format!(
                    "no custody receipt backs a {kind} deposit, and the log requires one"
                ));
            }
            if self.deposits.contains_key(reference) {
                return StepFlow::Refused(format!(
                    "a {kind} deposit carries the reference of a custody receipt that does not back it"
                ));
            }
        }
        migration.member = Some(Member::Reference(reference.clone()));
        StepFlow::More
    }

    /// From `V26`, refuses an upgrade over a receipt, live and under no terminal hold, of a transaction another
    /// receipt is held for, instead of guessing a cash repair, one receipt a unit.
    fn terminal_conflicts(&self, migration: &mut Migration) -> StepFlow {
        if !migration.crosses(ProtocolVersion::V26) {
            return StepFlow::Next;
        }
        let Some((reference, recorded)) = self.deposits.next_after(migration.reference()) else {
            migration.carried.held.clear();
            return StepFlow::Next;
        };
        if recorded.status != DepositStatus::Reversed
            && recorded.uncredited.is_none_or(|hold| !hold.reason.holds_deposit())
            && migration.carried.held.contains(&recorded.receipt.transaction_reference())
        {
            return StepFlow::Refused(
                "custody receipt conflicts with a retained terminal hold; verified migration required".into(),
            );
        }
        migration.member = Some(Member::Reference(reference.clone()));
        StepFlow::More
    }

    /// From `V31`, the payout capacity less the distributions earlier rules allocated from house cash without
    /// reserving it, which the activation puts in force once it has moved the ledgers.
    /// Error cases:
    /// - the allocations past what the cash can represent, or past the payout capacity
    fn distribution_cash(&self, migration: &mut Migration) -> Result<(), String> {
        if !migration.crosses(ProtocolVersion::V31) {
            return Ok(());
        }
        let allocated = self.staking.as_ref().map_or(0, |staking| staking.distributed.0);
        let amount = crate::withdrawal::from_usdc(allocated)
            .ok_or("inherited distribution reserve exceeds cash representation")?;
        migration.carried.distribution_cash = self
            .withdrawal_cash
            .map(|cash| {
                cash.raw()
                    .checked_sub(amount.raw())
                    .map(crate::Fixed::from_raw)
                    .ok_or("inherited distribution reserve overflows payout capacity")
            })
            .transpose()?;
        Ok(())
    }

    /// From `V90` staking keeps the total staked, which starts as the sum of the stakes: one account's a unit, refused
    /// past a total.
    fn staked_total(&self, migration: &mut Migration) -> StepFlow {
        if !migration.crosses(ProtocolVersion::V90) || self.staking.is_none() {
            return StepFlow::Next;
        }
        let next = self.staked.next_after(migration.account());
        let total = migration.carried.staked_total.get_or_insert(0);
        let Some((account, staked)) = next else { return StepFlow::Next };
        let Some(sum) = total.checked_add(staked.0) else {
            return StepFlow::Refused("the staked balances overflow a total".into());
        };
        *total = sum;
        migration.member = Some(Member::Account(*account));
        StepFlow::More
    }
}

/// A check's outcome as a step's.
fn refused_or_next(result: Result<(), String>) -> StepFlow {
    result.map_or_else(StepFlow::Refused, |()| StepFlow::Next)
}
