//! This module makes a log under vault custody accept deposits only as custody receipts.
//!
//! Under vault custody, each deposit reaches the engine as a custody receipt. The receipt carries the vault's deposit
//! id, payer, beneficiary and amount. The vault's exit checks each receipt against the vault's own deposit records. A
//! `Deposit`, a `HouseCapital` and an `AccessDeposit` each carry a reference of their own instead. The vault holds no
//! deposit under such a reference, so no USDC that the vault received backs the amount.
//!
//! The engine does not know which custody its log runs under, so the node records it. Under vault custody, the node
//! sends `RequireDepositReceipts` once, right before the activation of `ProtocolVersion::DEPOSIT_RECEIPTS_FROM`. Under
//! mock custody, the node sends nothing, and the deposits it sends keep their own references.
//!
//! The rule applies from the record on, whatever the log's protocol version. No log recorded it before the command
//! existed, so no earlier log replays otherwise. On a log that records `RequireDepositReceipts`, a `Deposit`, a
//! `HouseCapital` and an `AccessDeposit` are rejected before they are screened. None of them is held, left pending or
//! credited. The genesis's `HouseCapital` of zero, which the node also sends under vault custody, is still accepted. A
//! `RetryDepositScreening` of a pending deposit that no recorded receipt backs is rejected too, so such a deposit is
//! never credited.
//!
//! The activation of `ProtocolVersion::DEPOSIT_RECEIPTS_FROM` on such a log checks the held and pending deposits that
//! earlier commands recorded (`admin::activation`). On any log, the engine also rejects that activation while a held or
//! pending deposit is under the reference of a recorded receipt that does not back it. In
//! `ProtocolVersion::DEPOSIT_RECEIPTS_FROM` and later, it rejects a retry of such a pending deposit on any log. Under
//! vault custody, the node does not retry a pending deposit that no recorded receipt backs, with or without the record
//! (`Engine::unbacked_pending`).

use crate::access::{AccessDeposit, receipt_access_deposit};
use crate::command::Command;
use crate::deposits::DepositStatus;
use crate::engine::Engine;
use crate::event::{Event, Reject};
use crate::protocol::ProtocolVersion;

/// The reason a house capital move that carries a reference of its own is rejected on a log that accepts deposits
/// only as custody receipts.
const HOUSE_RECEIPT_REQUIRED: &str = "house capital moves require exact custody receipts";

/// The reason a retry of a pending deposit that no recorded receipt backs is rejected on a log that accepts deposits
/// only as custody receipts.
const RETRY_RECEIPT_REQUIRED: &str = "no custody receipt backs this pending deposit, and the log requires one";

/// The reason a retry of a pending deposit is rejected when the receipt under its reference does not back it.
const RETRY_RECEIPT_ELSEWHERE: &str = "the custody receipt under this pending deposit's reference does not back it";

impl Engine {
    /// Returns whether the log records `RequireDepositReceipts`, at any protocol version.
    pub fn records_deposit_receipts_required(&self) -> bool {
        self.deposit_receipts_required
    }

    /// Records that the log accepts deposits only as custody receipts, from this command on.
    /// Error cases:
    /// - the log already records it
    /// - `ProtocolVersion::DEPOSIT_RECEIPTS_FROM` or a later version applies, because no later activation would then
    ///   check the held and pending deposits that earlier commands recorded
    pub(crate) fn require_deposit_receipts(&mut self) -> Result<(), String> {
        if self.deposit_receipts_required {
            return Err("the log already requires custody receipts for deposits".into());
        }
        if self.protocol_version.checks_deposit_receipts() {
            let from = ProtocolVersion::DEPOSIT_RECEIPTS_FROM;
            return Err(format!("a log starts to require custody receipts for deposits only before {from:?} applies"));
        }
        self.deposit_receipts_required = true;
        Ok(())
    }

    /// Returns the rejection of `cmd`, or `None` for a command that the rule leaves alone.
    ///
    /// On a log that records `RequireDepositReceipts`, the engine rejects a deposit that carries a reference of its
    /// own: a `Deposit`, an `AccessDeposit`, or a `HouseCapital` other than the genesis's of zero. It also rejects a
    /// `RetryDepositScreening` of a pending deposit that no recorded receipt backs.
    ///
    /// A retry of a pending deposit rescreens the receipt recorded under the deposit's reference, where there is one.
    /// The engine rejects such a retry when that receipt does not back the deposit. This applies on every log in
    /// `ProtocolVersion::DEPOSIT_RECEIPTS_FROM` and later.
    pub(crate) fn unbacked_deposit_rejection(&self, cmd: &Command) -> Option<Event> {
        if let Command::RetryDepositScreening { chain_ref, .. } = cmd {
            let unbacked = self.unbacked_pending(chain_ref);
            if self.deposit_receipts_required {
                return unbacked.then(|| Event::AdminRejected { reason: RETRY_RECEIPT_REQUIRED.into() });
            }
            let receipt_recorded = self.deposits.contains_key(chain_ref);
            let rejects = self.protocol_version.checks_deposit_receipts() && receipt_recorded && unbacked;
            return rejects.then(|| Event::AdminRejected { reason: RETRY_RECEIPT_ELSEWHERE.into() });
        }
        if !self.deposit_receipts_required {
            return None;
        }
        let (account, amount, chain_ref) = match cmd {
            Command::Deposit { account, amount, chain_ref } => (Some(*account), *amount, chain_ref),
            Command::AccessDeposit { deposit, .. } => (deposit.account, deposit.amount, &deposit.chain_ref),
            Command::HouseCapital { amount, chain_ref } if !(chain_ref == "genesis" && amount.is_zero()) => {
                (None, *amount, chain_ref)
            }
            _ => return None,
        };
        Some(match account {
            Some(account) => Event::DepositRejected {
                account,
                amount,
                chain_ref: chain_ref.clone(),
                reason: Reject::CustodyReceiptRequired,
            },
            None => Event::AdminRejected { reason: HOUSE_RECEIPT_REQUIRED.into() },
        })
    }

    /// Returns whether a recorded receipt backs `deposit`, which is recorded under `reference` as a held deposit when
    /// `held` is true and as a pending deposit otherwise.
    ///
    /// A receipt backs it only when all of these hold:
    /// - the receipt recorded under `reference` is not reversed;
    /// - screening keeps the receipt uncredited, for a reason that holds it when `held` is true and for one that leaves
    ///   it pending otherwise;
    /// - the receipt's own deposit, with the payer that screening recorded, equals `deposit`.
    ///
    /// A command that carries its own reference can carry a receipt's reference. A held or pending deposit recorded
    /// that way carries the reference of a receipt that the engine credited, reversed or keeps uncredited for another
    /// deposit. These conditions tell such a deposit apart from the receipt's own.
    pub(crate) fn receipt_backs(&self, reference: &str, deposit: &AccessDeposit, held: bool) -> bool {
        self.deposits.get(reference).is_some_and(|recorded| {
            recorded.status != DepositStatus::Reversed
                && recorded.uncredited.is_some_and(|uncredited| {
                    uncredited.reason.holds_deposit() == held
                        && receipt_access_deposit(&recorded.receipt, uncredited.payer) == *deposit
                })
        })
    }

    /// Returns whether a deposit is pending under `reference` and no recorded receipt backs it
    /// (`Engine::receipt_backs`). A retry with clear evidence would credit such a deposit's amount, which no deposit
    /// the vault received backs. Where a receipt is recorded under the reference, the retry would rescreen that receipt
    /// instead. The engine rejects such a retry on a log that records `RequireDepositReceipts`. It also rejects one
    /// under a recorded receipt's reference on every log in `ProtocolVersion::DEPOSIT_RECEIPTS_FROM` and later. Under
    /// vault custody, the node does not send one on any log.
    pub fn unbacked_pending(&self, reference: &str) -> bool {
        self.pending_deposits.get(reference).is_some_and(|deposit| !self.receipt_backs(reference, deposit, false))
    }
}

#[cfg(test)]
mod tests {
    use alloy_primitives::B256;

    use super::*;
    use crate::Fixed;
    use crate::access::{AccessEvidence, AccessReject, SourceFailure, UncreditedReceipt};
    use crate::deposits::{DepositBeneficiary, DepositReceipt, RecordedDeposit};
    use crate::types::AccountId;

    /// The payer that screening records for the receipt. A `DepositReceipt` has no payer field.
    const PAYER: AccountId = AccountId([0xab; 20]);

    /// Returns a receipt of the vault's deposit 4.
    fn receipt() -> DepositReceipt {
        DepositReceipt {
            block: 104,
            block_hash: B256::repeat_byte(5),
            tx_hash: B256::repeat_byte(0x44),
            log_index: 0,
            transaction_deposit_index: 0,
            deposit_id: 4,
            beneficiary: DepositBeneficiary::Trader { account: AccountId([1; 20]) },
            amount: Fixed::from_int(25),
            event: None,
        }
    }

    #[test]
    fn a_receipt_backs_only_a_deposit_that_screening_keeps_as_it_keeps_the_receipt() {
        // The test builds a receipt and a deposit with the receipt's own fields under the receipt's reference. A
        // command that carries its own reference can record such a deposit.
        let receipt = receipt();
        let (reference, deposit) = (receipt.reference(), receipt_access_deposit(&receipt, Some(PAYER)));
        // Screening holds the receipt for a sanctioned payer, or leaves it pending while the source fails.
        for (receipt_held, reason) in [(true, AccessReject::PayerSanctioned), (false, AccessReject::EvidenceMissing)] {
            let mut engine = Engine::new();
            let uncredited = Some(UncreditedReceipt { payer: Some(PAYER), reason });
            let status = DepositStatus::Unfinalised;
            let recorded =
                RecordedDeposit { receipt: receipt.clone(), status, updated_at_seq: 1, uncredited, payer: Some(PAYER) };
            engine.deposits.insert(reference.clone(), recorded);
            assert!(engine.receipt_backs(&reference, &deposit, receipt_held), "the receipt's own deposit");
            assert!(!engine.receipt_backs(&reference, &deposit, !receipt_held), "a deposit kept otherwise");
            // A pending deposit that the held receipt does not back is never retried on a log that records the rule.
            engine.pending_deposits.insert(reference.clone(), deposit.clone());
            engine.deposit_receipts_required = true;
            let evidence = AccessEvidence::Failed { reason: SourceFailure::Unavailable };
            let retry = Command::RetryDepositScreening { chain_ref: reference.clone(), evidence };
            let rejected = Event::AdminRejected { reason: RETRY_RECEIPT_REQUIRED.into() };
            assert_eq!(engine.unbacked_pending(&reference), receipt_held);
            assert_eq!(engine.unbacked_deposit_rejection(&retry), receipt_held.then_some(rejected));
        }
    }

    #[test]
    fn a_retry_against_a_held_receipt_is_rejected_without_the_record_only_in_the_rules_version() {
        // Screening holds the receipt, and a pending deposit with the receipt's own fields is under its reference.
        let receipt = receipt();
        let (reference, deposit) = (receipt.reference(), receipt_access_deposit(&receipt, Some(PAYER)));
        let mut engine = Engine::new();
        let uncredited = Some(UncreditedReceipt { payer: Some(PAYER), reason: AccessReject::PayerSanctioned });
        let status = DepositStatus::Unfinalised;
        let recorded = RecordedDeposit { receipt, status, updated_at_seq: 1, uncredited, payer: Some(PAYER) };
        engine.deposits.insert(reference.clone(), recorded);
        engine.pending_deposits.insert(reference.clone(), deposit);
        let evidence = AccessEvidence::Failed { reason: SourceFailure::Unavailable };
        let retry = Command::RetryDepositScreening { chain_ref: reference, evidence };
        for (version, rejects) in
            [(ProtocolVersion::BEFORE_DEPOSIT_RECEIPTS, false), (ProtocolVersion::DEPOSIT_RECEIPTS_FROM, true)]
        {
            engine.protocol_version = version;
            let rejected = Event::AdminRejected { reason: RETRY_RECEIPT_ELSEWHERE.into() };
            assert_eq!(engine.unbacked_deposit_rejection(&retry), rejects.then_some(rejected), "{version:?}");
        }
    }
}
