//! From `V83`, a reorganisation's receipt moves applied as one command.
//!
//! A reorganisation above the finalised frontier can include each credited deposit again, unchanged,
//! at another vault deposit id: another deposit taking an earlier id shifts every later one up. Moved
//! one at a time, the first receipt would land on the id the next one's live receipt still holds, and
//! that receipt, though canonical, would be reversed through the cash path and its account closed out.
//! Here every orphan leaves its id before any replacement takes one, so each deposit moves as a
//! `Replace` does, with its cash and principal lock netting out, and a replacement may take an id only
//! from receipts that move away in the same command. A receipt the chain dropped reverses by its own
//! `Reverse`, which the custody watcher sequences before the moves.
//!
//! The command applies every move or none. It runs in stages, in the order below, and each stage processes its
//! moves or accounts one at a time (`ReorganisationStep`):
//!
//! - The engine checks each move. It then rejects any replacement whose vault id is held by a live receipt that
//!   does not move. A failed check rejects the command, naming the failed move, before any state changes.
//! - The engine finds whether each move's orphan and replacement are credited, from the orphan's record and the
//!   replacement's screening. It then moves cash for each move that changes its deposit's credit. A failure there
//!   undoes the cash already moved and rejects the command.
//! - The engine reverses each orphan, and then records each replacement.
//! - Each deposit that gains its credit repays any write-offs stored against it. Each trader's deposit that loses
//!   its credit is stored against the trader's account (`write_offs`).
//! - After every move has applied, the engine checks each trader's account that lost a credit for close-out. It closes
//!   out only an account whose equity is below its close-out level.
//!
//! In protocol version `V119` and later, a micro-step runs one step of a stage in each unit, such as one move's
//! check or one account's close-out. In protocol versions up to `V118`, a micro-step runs the whole reorganisation
//! in one unit.

use std::collections::BTreeSet;
use std::ops::Bound;

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::access::{AccessEvidence, CreditScreening, UncreditedReceipt};
use crate::deposits::{DepositReceipt, DepositReject, DepositStatus, DepositUpdate, Repayment};
use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::machine::Progress;
use crate::protocol::ProtocolVersion;
use crate::types::AccountId;

mod admit;

/// A live receipt whose transaction-local deposit is canonical again in another block, possibly at
/// another vault id, with the same beneficiary and amount: a `DepositUpdate::Replace` with the
/// replacement's vault caller and screening, as `Command::AccessCustodyReplacement` carries them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ReceiptMove {
    pub receipt: DepositReceipt,
    /// The orphan's revision the watcher read.
    pub observed_at_seq: u64,
    pub replacement: DepositReceipt,
    /// The replacement's reversal sequence, when that exact receipt was credited and reversed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement_reversed_at_seq: Option<u64>,
    /// The replacement's vault caller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payer: Option<AccountId>,
    /// The replacement's screening; none from a node that does not screen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<AccessEvidence>,
}

impl ReceiptMove {
    /// The move as the single `DepositUpdate::Replace` it applies as.
    pub fn update(&self) -> DepositUpdate {
        DepositUpdate::Replace {
            receipt: self.receipt.clone(),
            observed_at_seq: self.observed_at_seq,
            replacement: self.replacement.clone(),
            replacement_reversed_at_seq: self.replacement_reversed_at_seq,
        }
    }
}

/// A reorganisation under way (`Engine::reorganise`): what its checks have gathered, the moves that apply with what
/// keeps each one's principal out of cash, the accounts that lost a credit, and where it is.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reorganisation {
    /// The orphans' references, from which alone a replacement may take a vault id.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    orphans: BTreeSet<String>,
    /// The replacements' references, vault ids and transaction-local deposits, each named once.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    replacements: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    ids: BTreeSet<u64>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    transactions: BTreeSet<String>,
    /// The places of the moves that apply, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    plans: Vec<Plan>,
    /// The accounts that lost a credit, closed out once every move has applied.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    debited: BTreeSet<AccountId>,
    step: ReorganisationStep,
}

/// A move that applies, by its place, with what keeps its orphan's and its replacement's principal out of cash.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plan {
    at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    old: Option<UncreditedReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    new: Option<UncreditedReceipt>,
}

impl Plan {
    /// Whether the move changes its deposit's credit, so moves cash, and whether it credits.
    fn cash(&self) -> Option<bool> {
        (self.old.is_none() != self.new.is_none()).then_some(self.new.is_none())
    }
}

/// Where a reorganisation is: each stage walks the moves, the pending ones or the plans from `at`, one a unit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ReorganisationStep {
    /// Checking each move.
    Check { at: u64 },
    /// Refusing a replacement whose vault id a receipt that does not move holds.
    Conflicts { at: u64 },
    /// Reading what keeps each pending move's principal out of cash.
    Plan { at: u64 },
    /// Moving cash where a move changes its deposit's credit.
    Cash { at: u64 },
    /// Undoing the cash the plans before `at` moved, then refusing the move at `failed` for `reason`.
    Rollback { at: u64, failed: u64, reason: DepositReject },
    /// Reversing each orphan.
    Orphans { at: u64 },
    /// Recording each replacement.
    Replacements { at: u64 },
    /// Repaying or keeping each deposit whose credit changed.
    Settle {
        at: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repayment: Option<Repayment>,
    },
    /// Closing out each account that lost a credit, after the last.
    CloseOuts {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<AccountId>,
    },
}

impl Default for ReorganisationStep {
    fn default() -> Self {
        Self::Check { at: 0 }
    }
}

impl Engine {
    /// Applies a reorganisation's moves together, or none of them, reporting a refusal against the move
    /// that failed its checks.
    #[cfg(test)]
    pub(crate) fn reorganise_deposits(&mut self, moves: &[ReceiptMove], events: &mut Events) {
        let Progress::Done(()) = self.reorganise(moves, &mut None, events, false) else {
            unreachable!("the live path applies every move in one call")
        };
    }

    /// Applies a reorganisation's moves together, or none of them, the reorganisation kept in `walk`: from `V119` one
    /// move, pending move, plan or account a unit when `stepping`. Checks every move, then reverses every orphan and
    /// records every replacement, moving cash only where screening changes a deposit's credit. A move that has
    /// already applied is skipped.
    /// Error cases, each refusing the move and changing nothing:
    /// - a move fails a `Replace`'s checks (`check_replacement`), from `V88` its id below the finalised
    ///   frontier's deposit count among them
    /// - two moves name the same orphan, replacement, vault id or transaction-local deposit
    /// - a replacement's vault id is held by a live receipt that does not move in this command
    /// - a change in credited principal cannot be represented
    pub(crate) fn reorganise(
        &mut self,
        moves: &[ReceiptMove],
        walk: &mut Option<Reorganisation>,
        events: &mut Events,
        stepping: bool,
    ) -> Progress<()> {
        let Some(first) = moves.first() else {
            events.push(Event::AdminRejected { reason: "a reorganisation moves at least one receipt".into() });
            return Progress::Done(());
        };
        if self.protocol_version < ProtocolVersion::V83 {
            events.push(Event::CustodyDepositRejected {
                receipt: first.receipt.clone(),
                reason: DepositReject::ProtocolNotActive,
            });
            return Progress::Done(());
        }
        // Only the committed coverage keeps between units what a reorganisation under way has moved.
        let stepping = stepping && self.custody_indexes.is_some();
        let reorganisation = walk.get_or_insert_with(Reorganisation::default);
        loop {
            match self.reorganise_one(moves, reorganisation, events) {
                Ok(false) => {}
                Ok(true) => return Progress::Done(()),
                Err((at, reason)) => {
                    let receipt = moves[at as usize].receipt.clone();
                    events.push(Event::CustodyDepositRejected { receipt, reason });
                    return Progress::Done(());
                }
            }
            if stepping {
                return Progress::More;
            }
        }
    }

    /// One step of `reorganisation`: true once it is done, or the place of the move it refuses and why.
    /// Error cases:
    /// - as `reorganise`
    fn reorganise_one(
        &mut self,
        moves: &[ReceiptMove],
        reorganisation: &mut Reorganisation,
        events: &mut Events,
    ) -> Result<bool, (u64, DepositReject)> {
        let r = reorganisation;
        let move_at = |at: u64| &moves[at as usize];
        match r.step.clone() {
            ReorganisationStep::Check { at } if (at as usize) < moves.len() => {
                let move_ = move_at(at);
                let refused = |reason| (at, reason);
                self.check_subject(&move_.receipt).map_err(refused)?;
                let (orphan, replacement) = (&move_.receipt, &move_.replacement);
                let applies = self
                    .check_replacement(orphan, move_.observed_at_seq, replacement, move_.replacement_reversed_at_seq)
                    .map_err(refused)?;
                let distinct = r.orphans.insert(orphan.reference())
                    && r.replacements.insert(replacement.reference())
                    && r.ids.insert(replacement.deposit_id)
                    && r.transactions.insert(orphan.transaction_reference());
                if !distinct {
                    return Err(refused(DepositReject::InvalidReceipt));
                }
                if applies {
                    r.pending.push(at);
                }
                r.step = ReorganisationStep::Check { at: at + 1 };
            }
            ReorganisationStep::Check { .. } => {
                (r.replacements, r.ids, r.transactions) = Default::default();
                r.step = ReorganisationStep::Conflicts { at: 0 };
            }
            ReorganisationStep::Conflicts { at } if (at as usize) < r.pending.len() => {
                let replacement = &move_at(r.pending[at as usize]).replacement;
                let held = self.coverage_now().conflicts_at(replacement.deposit_id, &replacement.reference());
                if held.iter().any(|reference| !r.orphans.contains(reference)) {
                    return Err((r.pending[at as usize], DepositReject::ConflictingReceipt));
                }
                r.step = ReorganisationStep::Conflicts { at: at + 1 };
            }
            ReorganisationStep::Conflicts { .. } => {
                r.orphans = BTreeSet::new();
                r.step = ReorganisationStep::Plan { at: 0 };
            }
            ReorganisationStep::Plan { at } if (at as usize) < r.pending.len() => {
                let place = r.pending[at as usize];
                r.plans.push(self.plan_move(place, move_at(place)));
                r.step = ReorganisationStep::Plan { at: at + 1 };
            }
            ReorganisationStep::Plan { .. } => {
                r.pending = Vec::new();
                r.step = ReorganisationStep::Cash { at: 0 };
            }
            // Cash first, so a refusal leaves every balance as it was.
            ReorganisationStep::Cash { at } if (at as usize) < r.plans.len() => {
                let plan = r.plans[at as usize];
                r.step = ReorganisationStep::Cash { at: at + 1 };
                if let Some(credit) = plan.cash()
                    && let Err(reason) = self.move_deposit_cash(&move_at(plan.at).replacement, credit, true)
                {
                    r.step = ReorganisationStep::Rollback { at, failed: plan.at, reason };
                }
            }
            ReorganisationStep::Cash { .. } => r.step = ReorganisationStep::Orphans { at: 0 },
            ReorganisationStep::Rollback { at, failed, reason } => {
                let Some(undo) = at.checked_sub(1) else { return Err((failed, reason)) };
                let plan = r.plans[undo as usize];
                if let Some(credit) = plan.cash() {
                    self.move_deposit_cash(&move_at(plan.at).replacement, !credit, true)
                        .expect("restores the cash moved above");
                }
                r.step = ReorganisationStep::Rollback { at: undo, failed, reason };
            }
            // Every orphan leaves its id before any replacement takes one.
            ReorganisationStep::Orphans { at } if (at as usize) < r.plans.len() => {
                let plan = r.plans[at as usize];
                let orphan = &move_at(plan.at).receipt;
                let delta = if plan.old.is_none() { -orphan.amount } else { Fixed::ZERO };
                self.record_deposit(orphan, DepositStatus::Reversed, delta, plan.old, events)
                    .expect("a reversal displaces no receipt");
                if let Some(old) = plan.old {
                    self.track_uncredited(orphan, old, false);
                }
                r.step = ReorganisationStep::Orphans { at: at + 1 };
            }
            ReorganisationStep::Orphans { .. } => r.step = ReorganisationStep::Replacements { at: 0 },
            ReorganisationStep::Replacements { at } if (at as usize) < r.plans.len() => {
                let plan = r.plans[at as usize];
                let move_ = move_at(plan.at);
                let replacement = &move_.replacement;
                let delta = if plan.new.is_none() { replacement.amount } else { Fixed::ZERO };
                self.record_deposit(replacement, DepositStatus::Unfinalised, delta, plan.new, events)
                    .expect("checked above: only receipts that moved away held the id");
                self.deposits.get_mut(&replacement.reference()).expect("replacement recorded").payer = move_.payer;
                if let Some(new) = plan.new {
                    self.track_uncredited(replacement, new, true);
                    self.announce_uncredited(replacement, new, events);
                }
                r.step = ReorganisationStep::Replacements { at: at + 1 };
            }
            ReorganisationStep::Replacements { .. } => r.step = ReorganisationStep::Settle { at: 0, repayment: None },
            // Each account that lost a credit keeps every such principal before its one close-out, so the
            // write-off they leave counts against all of them.
            ReorganisationStep::Settle { at, repayment } if (at as usize) < r.plans.len() => {
                let plan = r.plans[at as usize];
                let replacement = &move_at(plan.at).replacement;
                let next = ReorganisationStep::Settle { at: at + 1, repayment: None };
                match (plan.old, plan.new, repayment) {
                    (Some(_), None, Some(mut repayment)) => {
                        r.step = match self.repay(&mut repayment, events, true) {
                            Progress::More => ReorganisationStep::Settle { at, repayment: Some(repayment) },
                            Progress::Done(()) => next,
                        };
                    }
                    (Some(_), None, None) => {
                        r.step = match self.start_repayment(replacement) {
                            Some(repayment) => ReorganisationStep::Settle { at, repayment: Some(repayment) },
                            None => next,
                        };
                    }
                    (None, Some(_), _) => {
                        r.debited.extend(self.keep_reversed_principal(replacement));
                        r.step = next;
                    }
                    _ => r.step = next,
                }
            }
            ReorganisationStep::Settle { .. } => r.step = ReorganisationStep::CloseOuts { after: None },
            ReorganisationStep::CloseOuts { after } => {
                let from = after.map_or(Bound::Unbounded, Bound::Excluded);
                let Some(account) = r.debited.range((from, Bound::Unbounded)).next().copied() else {
                    return Ok(true);
                };
                self.close_out_after_balance_change(account, events);
                r.step = ReorganisationStep::CloseOuts { after: Some(account) };
            }
        }
        Ok(false)
    }

    /// What keeps the orphan's and the replacement's principal of `move_`, at `at`, out of cash.
    fn plan_move(&self, at: u64, move_: &ReceiptMove) -> Plan {
        let old = self.deposits.get(&move_.receipt.reference()).expect("checked above").uncredited;
        let screening = CreditScreening { payer: move_.payer, evidence: move_.evidence.as_ref() };
        let new = self.replacement_refusal(&move_.receipt, &move_.replacement, screening);
        Plan { at, old, new }
    }
}

#[cfg(test)]
mod tests;
