//! What a reorganisation under way must hold before a unit goes on from it: each stage gathers only what the stages
//! after it read, the move it takes is one the command names, and what that unit does to the move's receipts,
//! cash and refusal is what an honest unit would find possible there.

use std::ops::Bound;

use crate::deposits::reorganisation::{Plan, Reorganisation, ReorganisationStep};
use crate::deposits::{DepositStatus, ReceiptMove};
use crate::engine::Engine;
use crate::protocol::ProtocolVersion;

impl Engine {
    /// Whether `reorganisation`, of `moves`, can go on here: with committed indexes no build is filling, from `V83`,
    /// each stage holding what the stages before it leave and nothing they have dropped, and the unit's move one whose
    /// receipts hold (`move_holds`):
    /// - checking, at or before the last move, the moves found to apply before it;
    /// - refusing or planning, the pending moves the command names, the next one's orphan recorded and the plans
    ///   so far one for each pending move before it;
    /// - moving cash, the next plan's what its move reads now, the move one that applies, its cash movable;
    /// - undoing, the move of the plan before it one that applies, its cash restorable;
    /// - reversing, the next move one that applies with the plan's refusal;
    /// - recording, the next orphan reversed and no live receipt at the replacement's id;
    /// - settling, a repayment only for a move that regains its credit, one that can go on (`admits_repayment`);
    /// - closing out, the next account kept is one.
    pub(crate) fn admits_reorganisation(&self, moves: &[ReceiptMove], reorganisation: &Reorganisation) -> bool {
        let committed = self.custody_indexes.as_ref().is_some_and(|custody| custody.build.is_none());
        if !committed || self.protocol_version < ProtocolVersion::V83 || moves.is_empty() {
            return false;
        }
        let r = reorganisation;
        let count = moves.len() as u64;
        let ordered = |places: &[u64], before: u64| {
            places.windows(2).all(|pair| pair[0] < pair[1]) && places.last().is_none_or(|last| *last < before)
        };
        let checked = r.replacements.is_empty() && r.ids.is_empty() && r.transactions.is_empty();
        let planned = r.orphans.is_empty()
            && r.pending.is_empty()
            && ordered(&r.plans.iter().map(|p| p.at).collect::<Vec<_>>(), count);
        let plan_at = |at: u64| r.plans.get(at as usize).copied();
        let move_of = |plan: Plan| &moves[plan.at as usize];
        let quiet = r.debited.is_empty();
        match &r.step {
            ReorganisationStep::Check { at } => *at <= count && ordered(&r.pending, *at) && r.plans.is_empty() && quiet,
            ReorganisationStep::Conflicts { at } => {
                checked
                    && (*at as usize) <= r.pending.len()
                    && ordered(&r.pending, count)
                    && r.plans.is_empty()
                    && quiet
            }
            ReorganisationStep::Plan { at } => {
                let next = r.pending.get(*at as usize).and_then(|place| moves.get(*place as usize));
                checked
                    && r.orphans.is_empty()
                    && ordered(&r.pending, count)
                    && r.plans.len() == *at as usize
                    && r.plans.iter().zip(&r.pending).all(|(plan, place)| plan.at == *place)
                    && next.is_none_or(|move_| self.deposits.contains_key(&move_.receipt.reference()))
                    && quiet
            }
            ReorganisationStep::Cash { at } => {
                checked
                    && planned
                    && quiet
                    && (*at as usize) <= r.plans.len()
                    && plan_at(*at).is_none_or(|plan| {
                        let move_ = move_of(plan);
                        self.move_applies(move_)
                            && self.plan_holds(plan, move_)
                            && plan.cash().is_none_or(|credit| self.cash_movable(move_, credit))
                    })
            }
            ReorganisationStep::Rollback { at, failed, .. } => {
                let undo = at.checked_sub(1).and_then(plan_at);
                checked
                    && planned
                    && quiet
                    && (*at as usize) <= r.plans.len()
                    && *failed < count
                    && undo.is_none_or(|plan| {
                        let move_ = move_of(plan);
                        self.move_applies(move_) && plan.cash().is_none_or(|credit| self.cash_movable(move_, !credit))
                    })
            }
            ReorganisationStep::Orphans { at } => {
                checked
                    && planned
                    && quiet
                    && (*at as usize) <= r.plans.len()
                    && plan_at(*at).is_none_or(|plan| {
                        let move_ = move_of(plan);
                        let recorded = self.deposits.get(&move_.receipt.reference());
                        self.move_applies(move_) && recorded.is_some_and(|recorded| recorded.uncredited == plan.old)
                    })
            }
            ReorganisationStep::Replacements { at } => {
                checked
                    && planned
                    && quiet
                    && (*at as usize) <= r.plans.len()
                    && plan_at(*at).is_none_or(|plan| {
                        let move_ = move_of(plan);
                        let reversed = self
                            .deposits
                            .get(&move_.receipt.reference())
                            .is_some_and(|recorded| recorded.status == DepositStatus::Reversed);
                        let replacement = &move_.replacement;
                        let coverage = self.coverage().expect("committed indexes hold the coverage");
                        self.move_holds(move_)
                            && reversed
                            && coverage.conflicts_at(replacement.deposit_id, &replacement.reference()).is_empty()
                    })
            }
            ReorganisationStep::Settle { at, repayment } => {
                checked
                    && planned
                    && (*at as usize) <= r.plans.len()
                    && match (plan_at(*at), repayment) {
                        (Some(plan), Some(repayment)) => {
                            let move_ = move_of(plan);
                            self.move_holds(move_)
                                && plan.old.is_some()
                                && plan.new.is_none()
                                && self.admits_repayment(repayment, &move_.replacement)
                        }
                        (Some(plan), None) => self.move_holds(move_of(plan)),
                        (None, None) => true,
                        (None, Some(_)) => false,
                    }
            }
            ReorganisationStep::CloseOuts { after } => {
                let from = after.map_or(Bound::Unbounded, Bound::Excluded);
                let next = r.debited.range((from, Bound::Unbounded)).next();
                checked && planned && next.is_none_or(|account| self.accounts.contains_key(account))
            }
        }
    }

    /// Whether `move_` holds as a unit may take it: its orphan the receipt recorded under its reference, and its
    /// replacement a valid receipt of the same transaction-local deposit, beneficiary and amount at another reference,
    /// recorded, if at all, as itself.
    fn move_holds(&self, move_: &ReceiptMove) -> bool {
        let (orphan, replacement) = (&move_.receipt, &move_.replacement);
        self.check_subject(orphan).is_ok()
            && self.check_subject(replacement).is_ok()
            && replacement.reference() != orphan.reference()
            && replacement.transaction_reference() == orphan.transaction_reference()
            && replacement.beneficiary == orphan.beneficiary
            && replacement.amount == orphan.amount
    }

    /// Whether `move_` still applies as its check found before any orphan was reversed (`check_replacement`).
    fn move_applies(&self, move_: &ReceiptMove) -> bool {
        self.move_holds(move_)
            && self.check_replacement(
                &move_.receipt,
                move_.observed_at_seq,
                &move_.replacement,
                move_.replacement_reversed_at_seq,
            ) == Ok(true)
    }

    /// Whether `plan` is what its move reads now: the orphan recorded with the plan's refusal, and the replacement's.
    fn plan_holds(&self, plan: Plan, move_: &ReceiptMove) -> bool {
        self.deposits.contains_key(&move_.receipt.reference()) && self.plan_move(plan.at, move_) == plan
    }

    /// Whether `move_`'s replacement's principal can move into cash (`credit`) or out of it with its lock, as the
    /// cash stage and its undoing move it: no overflow, and no lock below zero.
    fn cash_movable(&self, move_: &ReceiptMove, credit: bool) -> bool {
        self.deposit_cash_after(&move_.replacement, credit, true).is_ok_and(|(_, locked)| locked >= 0)
    }
}
