//! `apply`'s locals, and which walks they may hold under way, by the phase and the command: a decoded continuation whose
//! walks no honest unit leaves together is malformed (`Continuation::well_formed`).

use serde::{Deserialize, Serialize};

use crate::binary::BinarySettlement;
use crate::carry::CarryWalk;
use crate::command::{AdminCommand, Command};
use crate::corporate::TimelineWalk;
use crate::custody_indexes::TermsRefresh;
use crate::deposits::{FrontierAdvance, Reorganisation, Repayment};
use crate::election::DueElections;
use crate::emissions::EmissionClose;
use crate::event::Event;
use crate::governance::VotedWalk;
use crate::machine::Phase;
use crate::notes::{NotesSettle, TermsChange};
use crate::staking::StakingClose;
use crate::stress::StressRefresh;
use crate::types::Millis;

/// What `apply` keeps across its phases.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Locals {
    /// The engine's time before the command, which the phases after `Begin` measure from.
    #[serde(default)]
    pub(crate) last_now: Millis,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) notes_behind: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) staking_activation: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) corporate_margin: bool,
    /// A benchmark batch's or an activation's outcome, applied before the catch-up and reported by the dispatch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) early_outcome: Option<Event>,
    /// The emission close under way: the accumulator of its weights, their total and what is allocated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) emission: Option<EmissionClose>,
    /// The stress refresh under way: its NAV and the admin outcome it re-appends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) stress: Option<StressRefresh>,
    /// The notes' accrual to the epochs' ends passed and the change of terms due, under way before the command acts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) notes: Option<NotesSettle>,
    /// The staking epochs' closes under way: before the command acts, or after the activation that changes their
    /// reserves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) staking: Option<StakingClose>,
    /// A passed change's walk under way in its dispatch: its award's search for the advisory, or the accrual before
    /// its terms are set at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) voted: Option<VotedWalk>,
    /// The change of the notes' terms due after the command, under way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) note_terms: Option<TermsChange>,
    /// The settlement of the binaries past their expiry, under way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) binaries: Option<BinarySettlement>,
    /// The elections due before the command, taken in `Begin`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) elections: Option<DueElections>,
    /// A finalised frontier's advance under way in its dispatch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) frontier: Option<FrontierAdvance>,
    /// A reorganisation's moves under way in its dispatch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reorganisation: Option<Reorganisation>,
    /// A carried part's entries under way in its dispatch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) carry: Option<CarryWalk>,
    /// Whether a custody walk under way in its dispatch has changed a receipt, so its dispatch refreshes the exit terms
    /// at its end (`Engine::note_terms_stale`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) terms_stale: bool,
    /// The exit terms' refresh a custody command's changes call for, under way at the end of its dispatch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) terms: Option<TermsRefresh>,
    /// The repayment a credit started, under way at the end of its dispatch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) repayment: Option<Repayment>,
    /// From `V120`, once the timeline's phase is done, how many boundaries it began and when the first was, which the
    /// horizon guard reads (`horizon`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) timeline: Option<TimelineWalk>,
    /// From `V120`, in `apply` alone, the boundary counted from one at whose start the horizon guard defers the
    /// command, which the timeline takes as it begins (`horizon`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) defer_at: Option<u64>,
}

impl Locals {
    /// Whether each walk under way is one of `phase`, `cmd`'s: the staking closes' in an activation's early phase too,
    /// and the exit terms' refresh only for a command that may change a receipt. The dispatch's tail, the refresh and
    /// the repayment, starts only once the dispatch has done all else.
    pub(super) fn walks_fit(&self, phase: Phase, cmd: &Command) -> bool {
        let activation_close = phase == Phase::Early && self.staking_activation;
        let tail = self.terms.is_some() || self.repayment.is_some();
        let dispatched = self.early_outcome.is_none()
            && self.voted.is_none()
            && self.frontier.is_none()
            && self.reorganisation.is_none()
            && self.carry.is_none()
            && !self.terms_stale;
        (self.notes.is_none() || phase == Phase::NotesSettle)
            && (self.staking.is_none() || phase == Phase::StakingClose || activation_close)
            && (self.voted.is_none() || (phase == Phase::Dispatch && matches!(cmd, Command::ApplyProposal(_))))
            && (self.note_terms.is_none() || phase == Phase::NoteTerms)
            && (self.binaries.is_none() || phase == Phase::Binaries)
            && (self.elections.is_none() || phase == Phase::Begin)
            && (self.frontier.is_none() || (phase == Phase::Dispatch && matches!(cmd, Command::CustodyFinalised(_))))
            && (self.reorganisation.is_none()
                || (phase == Phase::Dispatch && matches!(cmd, Command::CustodyReorganisation { .. })))
            && (!self.terms_stale || phase == Phase::Dispatch)
            && (self.terms.is_none() || (phase == Phase::Dispatch && changes_receipts(cmd)))
            && (self.repayment.is_none() || phase == Phase::Dispatch)
            && (self.carry.is_none()
                || (phase == Phase::Dispatch && matches!(cmd, Command::Admin(AdminCommand::CarryState(_)))))
            && (!tail || dispatched)
    }

    /// Whether a walk of the dispatch's own is under way: a passed change's, which runs before any its action sets off;
    /// a custody command's or a carried part's, which set off none; or the exit terms' refresh or a credit's repayment,
    /// which run once the command's walks are done. The nested walks' stack is empty while one is.
    pub(super) fn dispatch_walk(&self) -> bool {
        self.voted.is_some()
            || self.frontier.is_some()
            || self.reorganisation.is_some()
            || self.carry.is_some()
            || self.terms_stale
            || self.terms.is_some()
            || self.repayment.is_some()
    }

    /// Whether no walk is under way and the horizon guard has neither a finished timeline's count nor a deferral to
    /// read, as at a restore point (`horizon::Restore`). Every local is named, so one added must be placed here.
    pub(super) fn walks_clear(&self) -> bool {
        let Self {
            last_now: _,
            notes_behind: _,
            staking_activation: _,
            corporate_margin: _,
            early_outcome: _,
            emission,
            stress,
            notes,
            staking,
            voted,
            note_terms,
            binaries,
            elections,
            frontier,
            reorganisation,
            carry,
            terms_stale,
            terms,
            repayment,
            timeline,
            defer_at,
        } = self;
        emission.is_none()
            && stress.is_none()
            && notes.is_none()
            && staking.is_none()
            && voted.is_none()
            && note_terms.is_none()
            && binaries.is_none()
            && elections.is_none()
            && frontier.is_none()
            && reorganisation.is_none()
            && carry.is_none()
            && !terms_stale
            && terms.is_none()
            && repayment.is_none()
            && timeline.is_none()
            && defer_at.is_none()
    }
}

/// Whether `cmd`'s dispatch may record a receipt or advance the finalised frontier, and so refresh the exit terms at its
/// end (`Engine::note_terms_stale`).
pub(in crate::machine) fn changes_receipts(cmd: &Command) -> bool {
    matches!(
        cmd,
        Command::CustodyFinalised(_)
            | Command::CustodyReorganisation { .. }
            | Command::CustodyDeposit(_)
            | Command::AccessCustodyDeposit { .. }
            | Command::AccessCustodyReplacement { .. }
            | Command::RetryDepositScreening { .. }
    )
}
