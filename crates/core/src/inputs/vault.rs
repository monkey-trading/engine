//! From `V121`, the vault's counter, which moves as the finalised custody frontier passes each deposit id: a frontier
//! to deposit count N extends it over the ids from its count to N, in id order, each from the one live receipt the
//! engine holds at that id, by its beneficiary and event: a trader's `Deposited(id, account, from, amount)`, the
//! house's `HouseDeposited(id, from, amount)` with a funding caller and `SurplusBooked(id, amount)` without one, the
//! amount in USDC base units. A micro-step counts one id a unit, the counter kept in the advance's walk, before the
//! advance covers any receipt (`deposits::frontier`), and a unit resumes only a counter that counting leaves
//! (`admits_vault_count`). A frontier past an id no live receipt holds, or whose receipt is past the frontier's block
//! or carries no event, is refused at that id, changing nothing. While the vault is counted, a credit, reinstatement,
//! replacement or move whose receipt carries no event is refused; credits above the frontier and their
//! reorganisations count nothing.

use alloy_primitives::{B256, U256, keccak256};
use alloy_sol_types::SolValue;
use serde::{Deserialize, Serialize};

use crate::deposits::{CustodyCheckpoint, DepositBeneficiary, DepositReceipt, DepositReject};
use crate::engine::Engine;
use crate::inputs::records::address;
use crate::inputs::{InputCounter, InputSource, OwnedRecord};
use crate::staking::USDC_SCALE;
use crate::types::AccountId;

/// The vault's deposit event a receipt rebuilds its record from: the timestamp in seconds of the block that emitted
/// it, and its funding caller, which `SurplusBooked` names none of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ReceiptEvent {
    pub time: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<AccountId>,
}

/// The record of the vault's deposit event `receipt` carries, as the vault records it.
/// Error cases:
/// - a receipt with no event, a trader's with no funding caller, or an amount that is not whole USDC base units
pub fn vault_record(receipt: &DepositReceipt) -> Result<OwnedRecord, String> {
    let event = receipt.event.ok_or("the receipt carries no event")?;
    let raw = receipt.amount.raw();
    if raw % USDC_SCALE != 0 || raw < 0 {
        return Err(format!("the receipt's amount {} is not whole USDC base units", receipt.amount));
    }
    let (id, amount) = (U256::from(receipt.deposit_id), U256::from((raw / USDC_SCALE) as u128));
    let (signature, fields) = match (receipt.beneficiary, event.from) {
        (DepositBeneficiary::Trader { account }, Some(from)) => (
            "Deposited(uint256,address,address,uint256)",
            (id, address(account), address(from), amount).abi_encode_params(),
        ),
        (DepositBeneficiary::Trader { .. }, None) => return Err("a trader's receipt names its funding caller".into()),
        (DepositBeneficiary::House, Some(from)) => {
            ("HouseDeposited(uint256,address,uint256)", (id, address(from), amount).abi_encode_params())
        }
        (DepositBeneficiary::House, None) => ("SurplusBooked(uint256,uint256)", (id, amount).abi_encode_params()),
    };
    Ok(OwnedRecord { kind: keccak256(signature), block: receipt.block, time: event.time, fields })
}

/// Whether `vault` is a counter a frontier's advance to deposit count `count` leaves between its units, counting from
/// `from`, the vault's counter before the command: its count, the next id, from `from`'s to `count`, and its hash, an
/// accumulator no check short of the walk itself verifies, `from`'s at `from`'s count and nonzero past it. The counter
/// before the command stands only where it is at `count` already, as no unit leaves it while an id remains to count:
/// the first unit counts one id before it returns.
pub(crate) fn admits_vault_count(from: InputCounter, vault: InputCounter, count: u64) -> bool {
    let counted = from.count < vault.count && vault.hash != B256::ZERO;
    vault.count <= count && (counted || (vault == from && from.count == count))
}

impl Engine {
    /// While the vault is counted, checks a receipt becoming live carries an event its record can be rebuilt from.
    /// Error cases:
    /// - any error case of `vault_record`
    pub(crate) fn check_receipt_event(&self, receipt: &DepositReceipt) -> Result<(), DepositReject> {
        if self.input_counter(InputSource::Vault).is_none() {
            return Ok(());
        }
        vault_record(receipt).map(drop).map_err(|_| DepositReject::InvalidReceiptEvent)
    }

    /// The vault's counter `counter` once it passes the deposit id its count names, which `checkpoint`'s advance passes:
    /// a frontier's advance counts each id from the counter's count to the frontier's deposit count, one a unit, before
    /// it covers any receipt (`Engine::advance_frontier`).
    /// Error cases:
    /// - no single live receipt holds the id, or its receipt is past the frontier's block or carries no event its
    ///   record can be rebuilt from
    pub(crate) fn count_vault_deposit(
        &self,
        counter: InputCounter,
        checkpoint: &CustodyCheckpoint,
    ) -> Result<InputCounter, String> {
        let id = counter.count;
        let coverage = self.coverage().expect("the frontier's advance builds the coverage first");
        let held = coverage.by_id.get(&id);
        let Some(reference) = held.filter(|held| held.len() == 1).and_then(|held| held.first()) else {
            return Err(format!("no single live receipt holds deposit id {id} the frontier passes"));
        };
        let receipt = &self.deposits.get(reference).expect("an indexed receipt is recorded").receipt;
        if receipt.block > checkpoint.block {
            return Err(format!("deposit id {id}'s receipt is in block {}, past the frontier's", receipt.block));
        }
        let record = vault_record(receipt).map_err(|reason| format!("deposit id {id}: {reason}"))?;
        Ok(counter.chain(&record.as_record()).expect("a count below the frontier's deposit count advances"))
    }

    /// While the vault is counted, the earliest emission time, in seconds, among the live receipts at the deposit ids
    /// its counter has yet to consume, from its count up, a receipt with no event counting as zero; `None` with none.
    pub fn oldest_uncounted_deposit(&self) -> Option<u64> {
        let counter = self.input_counter(InputSource::Vault)?;
        self.oldest_deposit_from(counter.count)
    }

    /// Returns the earliest emission time, in seconds, of the live receipts at deposit ids from `count` up. A receipt
    /// with no event counts as emitted at zero. Returns `None` when there is no such receipt. Given an earlier state's
    /// count, the time bounds the emission times of the deposits that state left uncounted, among the receipts this
    /// state holds.
    pub fn oldest_deposit_from(&self, count: u64) -> Option<u64> {
        let coverage = self.coverage().expect("indexes initialised");
        let references = coverage.by_id.range(count..).flat_map(|(_, held)| held);
        let recorded =
            references.map(|reference| self.deposits.get(reference).expect("an indexed receipt is recorded"));
        recorded.map(|recorded| recorded.receipt.event.map_or(0, |event| event.time)).min()
    }

    /// Records the vault's counter a frontier moved it to.
    pub(crate) fn set_vault_counter(&mut self, counter: Option<InputCounter>) {
        if let (Some(counter), Some(counters)) = (counter, self.input_counters.as_mut()) {
            counters.vault = Some(counter);
        }
    }

    /// Whether every receipt above the finalised frontier, live or reversed, carries an event its record can be
    /// rebuilt from, as `InitInputCounters` requires of a log that counts the vault.
    pub fn receipts_countable(&self) -> bool {
        self.check_receipts_above_frontier().is_ok()
    }

    /// Checks every receipt above the finalised frontier, live or reversed, carries an event its record can be
    /// rebuilt from, so the frontier can pass each one the vault's counter must count.
    /// Error cases:
    /// - a receipt above the frontier that does not (`vault_record`)
    pub(super) fn check_receipts_above_frontier(&self) -> Result<(), String> {
        let from = self.custody_checkpoint.map_or(0, |checkpoint| checkpoint.block + 1);
        let unrecorded = (self.deposits.range(format!("{from:020}:")..))
            .find(|(_, recorded)| vault_record(&recorded.receipt).is_err());
        match unrecorded {
            Some((reference, _)) => {
                Err(format!("receipt {reference} above the finalised frontier carries no event to count"))
            }
            None => Ok(()),
        }
    }
}
