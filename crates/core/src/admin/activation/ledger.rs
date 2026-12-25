//! The steps that move an activation's ledgers before the rule sets start: the markouts `V11` drops, the quotes `V21`
//! drops and the divergence shares `V13` takes, `V22`'s payout capacity, the tree `V27`, `V38` and `V43` discard with
//! `V35`'s launch rates, `V38`'s duplicate receipts, `V42`'s introduction budgets, `V46`'s bounded stress floors, and
//! the leaves `V77` and `V91` write for each receipt and deposit awaiting finality or screening.

use std::ops::Bound;

use crate::admin::activation::{Member, Migration, MigrationStep, StepFlow};
use crate::engine::Engine;
use crate::event::Events;
use crate::fixed::Fixed;
use crate::protocol::ProtocolVersion;

impl Engine {
    /// Runs one unit of a ledger step.
    pub(super) fn ledger_step(&mut self, migration: &mut Migration, events: &mut Events) -> StepFlow {
        use MigrationStep as S;
        let (from, to) = (migration.from, migration.to);
        let crossed = move |version| from < version && to >= version;
        match migration.step {
            // Markouts queued before `V11` carry no notional, so they would move no score, and they are in fill order
            // rather than the due order `V11` keeps.
            S::QueuedMarkouts if crossed(ProtocolVersion::V11) => taken(self.pop_markout().is_some()),
            // Quotes stored under earlier rules may come from outside the session open now.
            S::SessionQuotes if crossed(ProtocolVersion::V21) => {
                let Some(id) = self.walk_market(migration) else { return StepFlow::Next };
                let now = self.now;
                self.markets.get_mut(&id).expect("the walk takes a listed market").retain_session_quotes(now);
                StepFlow::More
            }
            S::DivergenceShares if crossed(ProtocolVersion::V13) => self.divergence_shares(migration),
            S::WithdrawalCash if crossed(ProtocolVersion::V22) => self.sum_withdrawal_cash(migration),
            S::RatesAndTotals => {
                self.start_rates(migration);
                StepFlow::Next
            }
            S::DuplicateReceipts if crossed(ProtocolVersion::V38) => self.duplicate_receipts(migration, events),
            // The lifetime count of introduced session keys becomes a refilling budget.
            S::IntroductionBudgets if crossed(ProtocolVersion::V42) => {
                let Some((account, _)) = self.session_keys.next_after(migration.account()) else {
                    return StepFlow::Next;
                };
                let account = *account;
                migration.member = Some(Member::Account(account));
                self.start_introduction_budget(account);
                StepFlow::More
            }
            S::StressFloors if crossed(ProtocolVersion::V46) => {
                let Some((id, market)) = self.markets.next_after(migration.market()) else { return StepFlow::Next };
                let (id, held) = (*id, market.stress.floor > 0);
                migration.member = Some(Member::Market(id));
                if held {
                    self.bound_stress_floor(id);
                }
                StepFlow::More
            }
            S::GlobalFloor if crossed(ProtocolVersion::V46) => {
                self.bound_global_stress_floor();
                StepFlow::Next
            }
            S::StressLevels if crossed(ProtocolVersion::V46) => {
                let Some(id) = self.walk_market(migration) else { return StepFlow::Next };
                self.restress_market(id, events);
                StepFlow::More
            }
            // Each credited receipt still awaiting finality, and each held receipt, takes its exit leaf at the next
            // root, and from `V91` each pending and held deposit its record leaf: each is recorded as changed.
            S::ExitCredits if crossed(ProtocolVersion::V77) => {
                self.ensure_hot_indexes();
                let unfinalised = &self.hot_indexes.as_ref().expect("indexes initialised").pending_deposits;
                let after = migration.reference().map_or(Bound::Unbounded, Bound::Excluded);
                let Some(reference) = unfinalised.range::<String, _>((after, Bound::Unbounded)).next().cloned() else {
                    return StepFlow::Next;
                };
                self.deposits.get_mut(&reference);
                migration.member = Some(Member::Reference(reference));
                StepFlow::More
            }
            S::ExitHolds if crossed(ProtocolVersion::V77) => self.touch_held_deposit(migration),
            S::PendingRecords if crossed(ProtocolVersion::V91) => {
                let Some((reference, _)) = self.pending_deposits.next_after(migration.reference()) else {
                    return StepFlow::Next;
                };
                let reference = reference.clone();
                self.pending_deposits.get_mut(&reference);
                migration.member = Some(Member::Reference(reference));
                StepFlow::More
            }
            S::HeldRecords if crossed(ProtocolVersion::V91) => self.touch_held_deposit(migration),
            _ => StepFlow::Next,
        }
    }

    /// From `V13`, the widest divergence bound over the markets, one market a unit, then the absolute divergence
    /// triggers in force become shares of it; a market already listed with a zero bound reaches a share above zero
    /// only once relisted with a positive one.
    fn divergence_shares(&mut self, migration: &mut Migration) -> StepFlow {
        if let Some((id, market)) = self.markets.next_after(migration.market()) {
            let bound = market.spec.price_rules.max_divergence_bps;
            migration.member = Some(Member::Market(*id));
            migration.carried.widest = Some(migration.carried.widest.map_or(bound, |widest| widest.max(bound)));
            return StepFlow::More;
        }
        let widest = migration.carried.widest.take();
        if let Some(params) = self.params.as_mut() {
            params.share_divergence_triggers(widest.unwrap_or(0));
        }
        StepFlow::Next
    }

    /// From `V22`, payout capacity is the conserved cash whose principal is final, summed one account a unit; locked
    /// principal joins it when its receipt finalises.
    fn sum_withdrawal_cash(&mut self, migration: &mut Migration) -> StepFlow {
        let unlocked = |cash: Fixed, locked: Fixed| cash - locked;
        if let Some((account, acct)) = self.accounts.next_after(migration.account()) {
            let cash = unlocked(acct.balance, acct.unfinalised_deposits);
            migration.member = Some(Member::Account(*account));
            migration.carried.withdrawal_cash = Some(migration.carried.withdrawal_cash.unwrap_or(Fixed::ZERO) + cash);
            return StepFlow::More;
        }
        let accounts = migration.carried.withdrawal_cash.take().unwrap_or(Fixed::ZERO);
        self.withdrawal_cash = Some(unlocked(self.house_cash, self.unfinalised_house_deposits) + accounts);
        StepFlow::Next
    }

    /// The tree `V27`, `V38` and `V43` discard, whose leaves change encoding with no command touching them (`V38`'s
    /// queue and pending leaves take their exit encodings and the exit terms leaf joins; `V43`'s open period results
    /// rehash under the gross-loss encoding); `V35`'s launch rates; then the payout capacity less the inherited
    /// distributions and the total staked the checks found.
    fn start_rates(&mut self, migration: &mut Migration) {
        if migration.crosses(ProtocolVersion::V27) {
            self.discard_tree();
        }
        if migration.crosses(ProtocolVersion::V35) {
            self.record_launch_rates();
        }
        if migration.crosses(ProtocolVersion::V38) || migration.crosses(ProtocolVersion::V43) {
            self.discard_tree();
        }
        if let Some(cash) = migration.carried.distribution_cash.take() {
            self.withdrawal_cash = Some(cash);
        }
        if let (Some(total), Some(staking)) = (migration.carried.staked_total.take(), self.staking.as_mut()) {
            staking.staked_total = Some(crate::emissions::TokenUnits(total));
        }
    }

    /// From `V38`, the exit refunds pending deposits by id, which two live receipts at one id would alias: each vault
    /// deposit id above the finalised frontier resolves its duplicates to its earliest live receipt, before the version
    /// this failure would refuse takes effect. A unit reverses one duplicate, or passes an id holding none; the walk's
    /// member is the last id passed, so an id with a duplicate left is taken again, as a reversal leaves the index.
    fn duplicate_receipts(&mut self, migration: &mut Migration, events: &mut Events) -> StepFlow {
        self.ensure_hot_indexes();
        let by_id = &self.hot_indexes.as_ref().expect("indexes initialised").above_frontier_by_id;
        let after = migration.id().map_or(Bound::Unbounded, Bound::Excluded);
        let Some((id, references)) = by_id.range((after, Bound::Unbounded)).next() else { return StepFlow::Next };
        let (id, references): (u64, Vec<String>) = (*id, references.iter().cloned().collect());
        if references.len() < 2 {
            migration.member = Some(Member::Id(id));
            return StepFlow::More;
        }
        let held = references.len();
        if let Err(reason) = self.reverse_next_duplicate(references, events) {
            return StepFlow::Refused(reason);
        }
        // A reversal takes its receipt out of the live receipts above the frontier, so the walk moves on.
        let left = self
            .hot_indexes
            .as_ref()
            .expect("indexes initialised")
            .above_frontier_by_id
            .get(&id)
            .map_or(0, |at| at.len());
        assert!(left < held, "a reversed receipt leaves the index at its id");
        StepFlow::More
    }

    /// Records the held deposit after the walk's cursor as changed, for its leaf at the next root.
    fn touch_held_deposit(&mut self, migration: &mut Migration) -> StepFlow {
        let Some((reference, _)) = self.held_deposits.next_after(migration.reference()) else { return StepFlow::Next };
        let reference = reference.clone();
        self.held_deposits.get_mut(&reference);
        migration.member = Some(Member::Reference(reference));
        StepFlow::More
    }
}

/// A queue walk's unit: whether it took a member.
fn taken(took: bool) -> StepFlow {
    if took { StepFlow::More } else { StepFlow::Next }
}
