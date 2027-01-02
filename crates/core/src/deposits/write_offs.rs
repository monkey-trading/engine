//! From `V83`, what the house writes off against an account after a reversal took a deposit's principal
//! from it, repaid from the same deposit's next credit.
//!
//! A credited receipt whose principal leaves its account's cash, by a reversal or a replacement that
//! loses its credit, can leave the account below zero, and once its positions close the house writes the
//! shortfall off (`BadDebt`), at once or, where a market cannot trade, later. The chain can include the
//! same transaction-local deposit again a few blocks on, and its principal is then credited whole, so
//! without more the client would keep the loss the house absorbed on top of the deposit that covered it.
//!
//! Each such deposit is kept against its account, in the order the reversals took them, until it is
//! credited again, and a write-off against the account is counted against the newest one kept. A
//! deposit's presence would have prevented the write-offs counted against it and against every deposit
//! kept after it, and none from before it was kept. The next credit of a kept deposit, as a new receipt,
//! a reinstatement, a replacement or a screening retry, with the same beneficiary and amount, pays the
//! house back those write-offs, oldest first, up to its principal, each paid back once, and takes that
//! back out of the account's emission result. What it leaves of its own count passes to the deposit kept
//! before it, which would have prevented it too. Each account's record is a leaf of its own
//! (`merkle::reversed`).
//!
//! A credit's repayment is the last work of its command's dispatch phase. The engine runs it after the refresh of the
//! exit terms (`Engine::custody_tail`). The command's later phases, such as the withdrawal approvals and the binaries
//! phase, run after the repayment. A micro-step processes one stored deposit in each unit, whether or not the custody
//! indexes are committed. A reorganisation repays within its own stages instead (`reorganisation`).

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::command::Command;
use crate::deposits::{DepositBeneficiary, DepositReceipt, DepositStatus, DepositUpdate};
use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::machine::{Progress, far_from_overflow};
use crate::merkle::Relaid;
use crate::protocol::ProtocolVersion;
use crate::types::AccountId;

/// From `V83`, an account's deposits whose principal a reversal took and that have not been credited
/// again, in the order they were taken.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ReversedDeposits {
    pub deposits: Vec<ReversedDeposit>,
}

/// A kept deposit's repayment under way, from its credit of `principal` in `transaction`: where the walk is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Repayment {
    pub(crate) account: AccountId,
    pub(crate) transaction: String,
    pub(crate) principal: Fixed,
    pub(crate) step: RepayStep,
}

/// Where a repayment is: finding the kept deposit, repaying from it on with what it has paid and has left, or
/// moving each deposit after it down a place with what the released deposit's count kept.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum RepayStep {
    Find { at: u64 },
    Repay { index: u64, at: u64, paid: Fixed, left: Fixed },
    Shift { index: u64, at: u64, paid: Fixed, released: Fixed },
}

/// One deposit whose principal a reversal took, and what the house has written off against it since.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ReversedDeposit {
    /// Its transaction-local identity (`DepositReceipt::transaction_reference`): with the principal, the
    /// deposit, as a reorganisation can run one transaction again with another amount.
    pub transaction: String,
    pub principal: Fixed,
    /// The write-offs against the account from when it was kept until the next deposit was kept, with
    /// those the deposits kept after it left, less what returning deposits have paid back of them.
    pub written_off: Fixed,
}

impl Engine {
    /// Closes out the beneficiary of `receipt`, whose credited principal has just left its cash, having
    /// from `V83` first kept the deposit against the account for its next credit.
    pub(crate) fn close_out_after_reversal(&mut self, receipt: &DepositReceipt, events: &mut Events) {
        let Some(account) = self.keep_reversed_principal(receipt) else { return };
        self.close_out_after_balance_change(account, events);
    }

    /// From `V83`, keeps `receipt`'s deposit, credited and just taken from its account's cash, against the
    /// account for its next credit. Returns the account, or `None` for the house's.
    pub(crate) fn keep_reversed_principal(&mut self, receipt: &DepositReceipt) -> Option<AccountId> {
        let DepositBeneficiary::Trader { account } = receipt.beneficiary else { return None };
        if self.protocol_version >= ProtocolVersion::V83 {
            let kept = ReversedDeposit {
                transaction: receipt.transaction_reference(),
                principal: receipt.amount,
                written_off: Fixed::ZERO,
            };
            let kept_deposits = &mut self.reversed_deposits.entry(account).or_default().deposits;
            kept_deposits.push(kept);
            // Only the new place's leaf changes, beside the count its account's leaf holds.
            let at = kept_deposits.len() as u64 - 1;
            self.record_relaid(Relaid::Reversed(account, at));
        }
        Some(account)
    }

    /// From `V83`, counts `amount` the house just wrote off against `account` against the newest deposit
    /// it keeps.
    pub(crate) fn count_write_off(&mut self, account: AccountId, amount: Fixed) {
        if self.protocol_version < ProtocolVersion::V83 || !self.reversed_deposits.contains_key(&account) {
            return;
        }
        // Looked up for change only when held: a lookup for change marks the account's leaf for the root.
        let reversed = self.reversed_deposits.get_mut(&account).expect("checked above");
        reversed.deposits.last_mut().expect("a kept record holds a deposit").written_off += amount;
        let newest = Relaid::Reversed(account, reversed.deposits.len() as u64 - 1);
        self.record_relaid(newest);
    }

    /// From `V83`, after `receipt`'s principal is credited: if it is a kept deposit of its account, with
    /// the same amount, releases it and repays the house the write-offs counted against it and the
    /// deposits kept after it, oldest first, up to its principal, taking that back out of the account's
    /// emission result. What is left of its own count passes to the deposit kept before it. The repayment
    /// is the last thing its command does, so it waits for the dispatch to walk it (`Engine::custody_tail`).
    pub(crate) fn repay_write_off(&mut self, receipt: &DepositReceipt) {
        if let Some(repayment) = self.start_repayment(receipt) {
            assert!(self.deferred_repayment.is_none(), "a command credits one receipt that may repay");
            self.deferred_repayment = Some(repayment);
        }
    }

    /// The repayment `receipt`'s credit starts, if its account keeps any deposit: from `V83`, a trader's.
    pub(crate) fn start_repayment(&self, receipt: &DepositReceipt) -> Option<Repayment> {
        let DepositBeneficiary::Trader { account } = receipt.beneficiary else { return None };
        if self.protocol_version < ProtocolVersion::V83 || !self.reversed_deposits.contains_key(&account) {
            return None;
        }
        let (transaction, principal) = (receipt.transaction_reference(), receipt.amount);
        Some(Repayment { account, transaction, principal, step: RepayStep::Find { at: 0 } })
    }

    /// Walks `repayment`: finds the kept deposit, repays from it on and moves each deposit after it down a place,
    /// each one a unit when `stepping`. Done once the house is repaid, or at once when the deposit is not kept.
    pub(crate) fn repay(&mut self, repayment: &mut Repayment, events: &mut Events, stepping: bool) -> Progress<()> {
        let account = repayment.account;
        loop {
            let held = self.reversed_deposits.get(&account).map_or(0, |reversed| reversed.deposits.len());
            match &mut repayment.step {
                RepayStep::Find { at } => {
                    let Some(deposit) = self.kept_deposit(account, *at) else { return Progress::Done(()) };
                    if deposit.transaction == repayment.transaction && deposit.principal == repayment.principal {
                        let (index, left) = (*at, repayment.principal);
                        repayment.step = RepayStep::Repay { index, at: index, paid: Fixed::ZERO, left };
                        continue;
                    }
                    *at += 1;
                }
                RepayStep::Repay { at, paid, left, .. } if *at < held as u64 => {
                    let deposit = self.kept_deposit_mut(account, *at);
                    let repaid = (*left).min(deposit.written_off);
                    deposit.written_off -= repaid;
                    (*paid, *left) = (*paid + repaid, *left - repaid);
                    self.record_relaid(Relaid::Reversed(account, *at));
                    *at += 1;
                }
                RepayStep::Repay { index, paid, .. } => {
                    let released = self.kept_deposit(account, *index).expect("the kept deposit is held").written_off;
                    let (index, paid) = (*index, *paid);
                    repayment.step = RepayStep::Shift { index, at: index, paid, released };
                    continue;
                }
                RepayStep::Shift { at, .. } if *at + 1 < held as u64 => {
                    let later = self.kept_deposit(account, *at + 1).expect("a later deposit is held").clone();
                    *self.kept_deposit_mut(account, *at) = later;
                    self.record_relaid(Relaid::Reversed(account, *at));
                    *at += 1;
                }
                RepayStep::Shift { index, paid, released, .. } => {
                    self.release_kept(account, *index, *released);
                    if paid.is_positive() {
                        self.accounts.get_mut(&account).expect("a credited receipt's account exists").balance -= *paid;
                        self.house_cash += *paid;
                        self.record_period_result(account, Fixed::ZERO, -*paid);
                        events.push(Event::WriteOffRepaid { account, amount: *paid });
                    }
                    return Progress::Done(());
                }
            }
            if stepping {
                return Progress::More;
            }
        }
    }

    /// Drops `account`'s last kept deposit, each before it moved down a place, and passes `released`, what the
    /// released deposit's count kept, to the deposit kept before it, at `index - 1`.
    fn release_kept(&mut self, account: AccountId, index: u64, released: Fixed) {
        let reversed = self.reversed_deposits.get_mut(&account).expect("the account keeps deposits");
        reversed.deposits.pop();
        let emptied = reversed.deposits.len() as u64;
        if let Some(earlier) = index.checked_sub(1) {
            reversed.deposits[earlier as usize].written_off += released;
            self.record_relaid(Relaid::Reversed(account, earlier));
        }
        self.record_relaid(Relaid::Reversed(account, emptied));
        if self.reversed_deposits.get(&account).is_some_and(|reversed| reversed.deposits.is_empty()) {
            self.reversed_deposits.remove(&account);
        }
    }

    /// `account`'s deposit kept at `at`, if any.
    fn kept_deposit(&self, account: AccountId, at: u64) -> Option<&ReversedDeposit> {
        self.reversed_deposits.get(&account).and_then(|reversed| reversed.deposits.get(usize::try_from(at).ok()?))
    }

    /// `account`'s deposit kept at `at`, for change.
    fn kept_deposit_mut(&mut self, account: AccountId, at: u64) -> &mut ReversedDeposit {
        let reversed = self.reversed_deposits.get_mut(&account).expect("the account keeps deposits");
        &mut reversed.deposits[at as usize]
    }

    /// The receipt whose credit `cmd` may repay a write-off from: a credit's, reinstatement's or replacement's, or the
    /// receipt a screening retry credits.
    pub(crate) fn repaying_receipt(&self, cmd: &Command) -> Option<DepositReceipt> {
        let updated = |update: &DepositUpdate| match update {
            DepositUpdate::Credit { receipt } | DepositUpdate::Reinstate { receipt, .. } => Some(receipt.clone()),
            DepositUpdate::Replace { replacement, .. } => Some(replacement.clone()),
            DepositUpdate::Finalise { .. } | DepositUpdate::Reverse { .. } => None,
        };
        match cmd {
            Command::CustodyDeposit(update) | Command::AccessCustodyReplacement { update, .. } => updated(update),
            Command::AccessCustodyDeposit { receipt, .. } => Some(receipt.clone()),
            Command::RetryDepositScreening { chain_ref, .. } => {
                self.deposits.get(chain_ref).map(|recorded| recorded.receipt.clone())
            }
            _ => None,
        }
    }

    /// Whether a repayment under way can go on here, for `receipt`, the receipt whose credit started it: its
    /// account, transaction and principal are the receipt's, recorded as itself, live and credited; found, the kept
    /// deposit is still where it was found, unless every deposit after it has moved down; past the first deposit it
    /// repays from or moves, since a unit takes that one before it yields; and what it has repaid and has left sum to
    /// its principal.
    pub(crate) fn admits_repayment(&self, repayment: &Repayment, receipt: &DepositReceipt) -> bool {
        let credited = self.deposits.get(&receipt.reference()).is_some_and(|recorded| {
            recorded.receipt == *receipt && recorded.status != DepositStatus::Reversed && recorded.uncredited.is_none()
        });
        let started = self.start_repayment(receipt).is_some_and(|started| {
            (started.account, &started.transaction, started.principal)
                == (repayment.account, &repayment.transaction, repayment.principal)
        });
        if !credited || !started {
            return false;
        }
        let account = repayment.account;
        let held = self.reversed_deposits.get(&account).map_or(0, |reversed| reversed.deposits.len()) as u64;
        let is_kept = |at: u64| {
            self.kept_deposit(account, at).is_some_and(|deposit| {
                deposit.transaction == repayment.transaction && deposit.principal == repayment.principal
            })
        };
        let sums = |paid: Fixed, rest: Fixed| {
            !paid.is_negative()
                && !rest.is_negative()
                && paid.raw().checked_add(rest.raw()) == Some(repayment.principal.raw())
        };
        match &repayment.step {
            RepayStep::Find { at } => *at <= held,
            RepayStep::Repay { index, at, paid, left } => {
                is_kept(*index) && index < at && *at <= held && sums(*paid, *left)
            }
            RepayStep::Shift { index, at, paid, released } => {
                let paid_fits = !paid.is_negative() && *paid <= repayment.principal;
                index < at && *at < held && paid_fits && !released.is_negative() && far_from_overflow(*released)
            }
        }
    }
}
