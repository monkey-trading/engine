//! An activation as the steps of its migration. `AdminCommand::ActivateProtocol` and `ActivateCustodyFinality` start a
//! `Migration` from the version in force to the one they name. The phase the command applies in then runs its steps
//! in this order, which replay depends on: the checks (`checks`), the custody and ledger moves (`ledger`), the rule
//! sets each later version starts (`rules`), and the tail, which puts the version in force. Each step does nothing
//! unless the activation crosses its own version. A step that walks a population takes one member a unit in a
//! micro-step: an account, a market, a session-key record, a sub-account link, a receipt, a deposit id or a queued
//! markout.
//!
//! A walk is a step that processes the members of one collection in key order, one member in each unit. The
//! migration stores the walk's place as a cursor in `Migration::member`. The cursor is the last member the walk has
//! finished. A member can take more than one unit. The walk over duplicate receipts reverses one duplicate in each
//! unit and moves its cursor past a deposit id only once that id has no duplicate left. A walk over a queue takes each
//! member from the queue's head instead, and needs no cursor. Some steps sum a value over their walk, such as the
//! total staked or the accounts' payout capacity. Such a step carries its running sum in the migration (`Carried`).
//! No step therefore collects the whole population first.
//!
//! The live path runs every step in one call. A refusal ends the migration where
//! it is found, leaving what the steps before it did, as the activation did when it ran in one piece.
//!
//! A step that walks nothing runs whole in the unit that reaches it, and the steps after it may run in the same
//! unit. Among such steps are:
//!
//! - the checks, which read the parameters and the listed markets;
//! - the custody finality activation's lock of its legacy credits (`MigrationStep::LegacyLocks`), which needs the
//!   whole list of credits;
//! - the tail, which rebuilds the derived indexes without recording their reads (`Engine::untracked`).

mod checks;
mod ledger;
mod rules;
mod steps;
pub use steps::MigrationStep;

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::admin::activation::steps::Walks;
use crate::admin::admin_event;
use crate::command::{AdminCommand, Command, Sequenced};
use crate::engine::Engine;
use crate::fixed::Fixed;
use crate::machine::{Flow, Phase, Run};
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId};

/// The last member a walk took.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Member {
    Account(AccountId),
    Market(MarketId),
    /// A receipt's or a deposit's chain reference.
    Reference(String),
    /// A vault deposit id.
    Id(u64),
}

/// What a step hands on to a later one, each only while a step that reads it is still to run.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Carried {
    /// The transactions of the receipts under a terminal hold, which `TerminalConflicts` reads: one for each
    /// transaction screening held for good, which no committed index lists.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) held: BTreeSet<String>,
    /// The payout capacity `DistributionCash` leaves, which `RatesAndTotals` puts in force.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) distribution_cash: Option<Fixed>,
    /// The stake summed so far, which `RatesAndTotals` puts in force as the total staked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) staked_total: Option<u128>,
    /// The widest divergence bound so far.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) widest: Option<i64>,
    /// The accounts' payout capacity summed so far.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) withdrawal_cash: Option<Fixed>,
}

/// An activation under way: the versions it carries the log between, the step it is at, the last member of the
/// step's walk and what its steps hand on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Migration {
    pub(crate) from: ProtocolVersion,
    pub(crate) to: ProtocolVersion,
    pub(crate) step: MigrationStep,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) member: Option<Member>,
    #[serde(default)]
    pub(crate) carried: Carried,
}

/// How a step's unit left it.
pub(crate) enum StepFlow {
    /// The step is done; the next one runs in the same unit.
    Next,
    /// A walk took a member and may have more.
    More,
    /// The activation is refused, for this reason.
    Refused(String),
}

impl Migration {
    /// Whether the activation crosses `version`.
    fn crosses(&self, version: ProtocolVersion) -> bool {
        self.from < version && self.to >= version
    }

    /// Moves to `step`, its walk not yet begun.
    fn enter(&mut self, step: MigrationStep) {
        self.step = step;
        self.member = None;
    }

    /// The account a walk last took.
    fn account(&self) -> Option<&AccountId> {
        match &self.member {
            Some(Member::Account(account)) => Some(account),
            _ => None,
        }
    }

    /// The market a walk last took.
    fn market(&self) -> Option<&MarketId> {
        match &self.member {
            Some(Member::Market(market)) => Some(market),
            _ => None,
        }
    }

    /// The reference a walk last took.
    fn reference(&self) -> Option<&String> {
        match &self.member {
            Some(Member::Reference(reference)) => Some(reference),
            _ => None,
        }
    }

    /// The deposit id a walk last took.
    fn id(&self) -> Option<u64> {
        match &self.member {
            Some(Member::Id(id)) => Some(*id),
            _ => None,
        }
    }

    /// Whether the market walk at `step` is still to take `market`: a walk at a later step, or this one's past its
    /// cursor.
    fn takes(&self, step: MigrationStep, market: MarketId) -> bool {
        self.step < step || (self.step == step && self.market().is_none_or(|last| market > *last))
    }

    /// Whether a walk still to run reads `market`'s launch bands, as `V76`'s price rule bounds and `V97`'s
    /// guaranteed stops take them, and `V52`'s walk does not write them first.
    fn needs_bands(&self, market: MarketId) -> bool {
        let reads = |step, version| self.crosses(version) && self.takes(step, market);
        let reads = reads(MigrationStep::PriceRuleBounds, ProtocolVersion::V76)
            || reads(MigrationStep::GuaranteedStops, ProtocolVersion::V97);
        reads && !(self.crosses(ProtocolVersion::V52) && self.takes(MigrationStep::LaunchBands, market))
    }

    /// Whether a unit can resume this migration of `sequenced`, at `phase` with `staking_activation` noted: the
    /// activation the command names, to a later version, in the phase it applies in, noted as closing the overdue
    /// epoch after it exactly when it does, inside a walk the activation runs, as every unit but the last ends, with
    /// the walk's cursor of its kind and each carried value only from an activation that crosses its version, while a
    /// step that reads it is still to run, and, for a sum a later step adds to, far from overflow.
    pub(crate) fn fits(&self, phase: Phase, sequenced: &Sequenced, staking_activation: bool) -> bool {
        use MigrationStep as S;
        let Some(admin) = activation_command(&sequenced.cmd) else { return false };
        let named = match admin {
            AdminCommand::ActivateProtocol { version } | AdminCommand::ActivateCustodyFinality { version, .. } => {
                *version
            }
            _ => return false,
        };
        let staking = sequenced.cmd.changes_staking_reserves(self.from);
        let early = self.from >= ProtocolVersion::V23 && (sequenced.cmd.is_activation() || staking);
        let in_phase = phase == if early { Phase::Early } else { Phase::Dispatch };
        let Some((walks, version)) = self.step.walk() else { return false };
        let member_fits = matches!(
            (&self.member, walks),
            (None, _)
                | (Some(Member::Account(_)), Walks::Accounts)
                | (Some(Member::Market(_)), Walks::Markets)
                | (Some(Member::Reference(_)), Walks::References)
                | (Some(Member::Id(_)), Walks::Ids)
        );
        let carried = &self.carried;
        let within = |last: MigrationStep| self.step <= last;
        let carried_fits = (carried.held.is_empty() || matches!(self.step, S::TerminalHolds | S::TerminalConflicts))
            && carried.distribution_cash.is_none_or(|cash| {
                self.crosses(ProtocolVersion::V31) && within(S::RatesAndTotals) && far_from_overflow(cash)
            })
            && (carried.staked_total.is_none()
                || self.crosses(ProtocolVersion::V90) && (S::StakedTotal..=S::RatesAndTotals).contains(&self.step))
            && (carried.widest.is_none() || self.step == S::DivergenceShares)
            && carried.withdrawal_cash.is_none_or(|sum| self.step == S::WithdrawalCash && far_from_overflow(sum));
        named == self.to
            && self.crosses(version)
            && in_phase
            && staking == staking_activation
            && member_fits
            && carried_fits
    }
}

impl crate::machine::Continuation {
    /// The step an activation under way is at.
    pub fn migration_step(&self) -> Option<MigrationStep> {
        self.migration.as_ref().map(|migration| migration.step)
    }

    /// Whether a unit can resume the activation under way, if any, at `phase` over `sequenced`: alone, with no nested
    /// walk or epoch close under way, as its outcome starts the close and the walks its steps set off run inline, and
    /// where its command applies it (`Migration::fits`).
    pub(crate) fn migration_fits(&self, phase: Phase, sequenced: &Sequenced) -> bool {
        let locals = &self.program.locals;
        self.migration.as_ref().is_none_or(|migration| {
            self.program.work.is_empty()
                && locals.staking.is_none()
                && migration.fits(phase, sequenced, locals.staking_activation)
        })
    }
}

impl Engine {
    /// Whether this engine's state is one `migration` can be under way over: from the version in force, with the
    /// launch bands written of every listed market a walk still to run reads them of, unless `V52`'s walk still to run
    /// writes them first, so a continuation that skipped that walk, or part of it, is refused before a unit reads a
    /// market with none. It reads every listed market, so a step's witness gives them all.
    pub(crate) fn admits_migration(&self, migration: &Migration) -> bool {
        let banded = |id: &MarketId| self.operator_bounds.launch_bands.contains_key(id);
        migration.from == self.protocol_version
            && self.markets.keys().all(|id| !migration.needs_bands(*id) || banded(id))
    }

    /// Starts the activation to `to` from the version in force: its checks and migrations run as the steps of a
    /// `Migration`, which the phase the command applies in runs to its outcome (`Engine::migrate`).
    pub(super) fn start_activation(&mut self, to: ProtocolVersion) {
        let from = self.protocol_version;
        let step = MigrationStep::LegacyCredits;
        self.migration = Some(Migration { from, to, step, member: None, carried: Carried::default() });
    }

    /// Runs the activation under way, one walk's member a unit when stepping, and returns its outcome once it ends:
    /// none while a walk has more to take.
    pub(crate) fn migrate(&mut self, run: &mut Run<'_>) -> Option<Result<(), String>> {
        let mut migration = self.migration.take().expect("an activation under way");
        let outcome = loop {
            match self.migration_step(&mut migration, run) {
                StepFlow::Next => match migration.step.next() {
                    Some(step) => migration.enter(step),
                    None => break Some(Ok(())),
                },
                StepFlow::More if run.stepping => break None,
                StepFlow::More => {}
                StepFlow::Refused(reason) => break Some(Err(reason)),
            }
        };
        if outcome.is_none() {
            self.migration = Some(migration);
        }
        outcome
    }

    /// Runs the steps of the activation `early` applies, one walk's member a unit when stepping, then its outcome.
    pub(crate) fn early_activation(&mut self, run: &mut Run<'_>) -> Flow {
        let Some(result) = self.migrate(run) else { return Flow::More };
        self.early_outcome(run, result)
    }

    /// Runs the steps of the activation `dispatch` applies, one walk's member a unit when stepping, then its outcome.
    pub(crate) fn dispatch_activation(&mut self, run: &mut Run<'_>) -> Flow {
        let Some(result) = self.migrate(run) else { return Flow::More };
        run.events.push(admin_event(result));
        Flow::Next
    }

    /// Runs one unit of the migration's step.
    fn migration_step(&mut self, migration: &mut Migration, run: &mut Run<'_>) -> StepFlow {
        use MigrationStep as S;
        let (cmd, events) = (&run.cmd.cmd, &mut run.events);
        match migration.step {
            S::LegacyCredits
            | S::Checks
            | S::TerminalHolds
            | S::TerminalConflicts
            | S::EightByteHolds
            | S::EightBytePending
            | S::UnbackedHolds
            | S::UnbackedPending
            | S::DistributionCash
            | S::StakedTotal
            | S::LegacyLocks => self.check_step(migration, cmd),
            S::QueuedMarkouts
            | S::SessionQuotes
            | S::DivergenceShares
            | S::WithdrawalCash
            | S::RatesAndTotals
            | S::DuplicateReceipts
            | S::IntroductionBudgets
            | S::StressFloors
            | S::GlobalFloor
            | S::StressLevels
            | S::ExitCredits
            | S::ExitHolds
            | S::PendingRecords
            | S::HeldRecords => self.ledger_step(migration, events),
            S::Tail => {
                self.activation_tail(migration, run.stepping);
                StepFlow::Next
            }
            _ => self.rule_step(migration),
        }
    }

    /// Takes the market after a market walk's cursor as its member; none once the walk has taken every market.
    fn walk_market(&self, migration: &mut Migration) -> Option<MarketId> {
        let id = *self.markets.next_after(migration.market())?.0;
        migration.member = Some(Member::Market(id));
        Some(id)
    }

    /// Puts the version in force: from `V50` the time in office counts from now, with an election's candidate seated
    /// first, as rules before `V47` record none; from `V83` an epoch already ended counts to now; from `V114` the
    /// collections that take leaves of their own start moving, in the early phase's units after this one or, for an
    /// activation from before `V23`, all in this one (`activate_relayout`); from `V119` the committed custody indexes
    /// start, which the derived indexes then leave the receipts to, built one item a unit after the other walks or,
    /// from before `V23`, all in this one (`start_custody_indexes`); the derived indexes are rebuilt for the rules in
    /// force, reading nothing a step's witness gives, as a step rebuilds them; from `V116` the leaves a witness is
    /// complete against start, the accounts' count leaves written one a unit after the relayout or, from before `V23`,
    /// all in this one (`start_witness_leaves`); from `V118` the snapshots captured before it start splitting into
    /// their holders' leaves, one holder a unit after those walks (`start_snapshot_split`). An activation that crosses
    /// `V123` starts moving the largest parts of the remaining state into leaves of their own (`activate_lodging`).
    /// They move one a unit after the other walks. An activation from protocol version `V22` or earlier moves them all
    /// in this unit. An activation that crosses `ProtocolVersion::NOTICE_LEAVES` moves the markets' pending listing
    /// notices into leaves of their own, one market in each unit (`activate_notice_lodging`). An activation from `V22`
    /// or earlier moves the notices in this unit too, with the other parts. When `stepping`, a root taken between the
    /// migration's units hashed the changes made so far under the version before, which may encode them otherwise. The
    /// tree is therefore discarded, and the next root hashes every leaf.
    fn activation_tail(&mut self, migration: &Migration, stepping: bool) {
        let counts_office = migration.crosses(ProtocolVersion::V50);
        let inherits_office = migration.crosses(ProtocolVersion::V83);
        self.set_protocol_version(migration.to);
        if stepping {
            self.discard_tree();
        }
        if counts_office {
            self.settle_operator_candidate();
            self.start_time_in_office();
        }
        if inherits_office {
            self.inherit_time_in_office();
        }
        if migration.crosses(ProtocolVersion::V114) {
            self.activate_relayout(migration.from);
        }
        if migration.crosses(ProtocolVersion::V119) {
            self.start_custody_indexes(migration.from);
        }
        let to = migration.to;
        // Each rebuild keeps its index untracked (`Engine::untracked`).
        if to >= ProtocolVersion::V26 {
            self.hot_indexes = None;
            self.ensure_hot_indexes();
        }
        self.rebuild_closeout_index();
        // From `V116` the leaves a step's witness is complete against, the accounts' counts walked one a unit.
        if migration.crosses(ProtocolVersion::V116) {
            self.start_witness_leaves();
            // One that applies in the dispatch has no later early units to walk in, so it walks them all now.
            while migration.from < ProtocolVersion::V23 && self.write_next_counts() {}
        }
        // From `V118` the snapshots captured before it move into their holders' leaves, one a unit after the earlier
        // walks. Corporate actions need `V23`, so an activation that applies in the dispatch finds none to split.
        if migration.crosses(ProtocolVersion::V118) {
            self.start_snapshot_split();
        }
        // The largest parts of the remaining state move into leaves of their own, one a unit after the other walks. An
        // activation from protocol version `V22` or earlier moves them all in this unit.
        if migration.crosses(ProtocolVersion::V123) {
            self.activate_lodging(migration.from);
        }
        // The markets' pending listing notices then move into leaves of their own, one market in each unit.
        if migration.crosses(ProtocolVersion::NOTICE_LEAVES) {
            self.activate_notice_lodging(migration.from);
        }
    }
}

/// Whether `amount` is at most half the range from zero, so adding another such amount, or putting it in force where
/// later arithmetic adds to it, cannot overflow.
fn far_from_overflow(amount: Fixed) -> bool {
    amount.raw().unsigned_abs() <= i128::MAX.unsigned_abs() / 2
}

/// The admin command `cmd` carries as the node sequences it or as a passed vote applies it.
pub(crate) fn activation_command(cmd: &Command) -> Option<&AdminCommand> {
    match cmd {
        Command::Admin(admin) => Some(admin),
        Command::ApplyProposal(voted) => Some(&voted.command),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
