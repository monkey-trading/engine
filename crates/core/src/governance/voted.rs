//! A passed normal change applied once its notice has run. Two of the commands a vote carries walk a set, which a
//! micro-step takes one member a unit (`machine`): an award's search of the awards for its advisory, and terms set at
//! once, which wait for every note holding to accrue under the terms they replace.
//!
//! A passed change's own walk runs first. The walks that its command's action sets off (`admin::walks`) run after
//! it, and the command's outcome follows them.

use serde::{Deserialize, Serialize};

use crate::awards::AwardScan;
use crate::command::AdminCommand;
use crate::engine::Engine;
use crate::event::Events;
use crate::governance::VotedChange;
use crate::machine::Progress;
use crate::merkle::Relaid;
use crate::notes::HolderAccrual;
use crate::protocol::ProtocolVersion;
use crate::types::Millis;

/// A passed change's walk under way: its award's search for the advisory, or the accrual before its terms are set.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum VotedWalk {
    Award(AwardScan),
    Terms(HolderAccrual),
}

impl Engine {
    /// Applies the passed normal change `voted` names, once its notice has run; it is spent whether
    /// or not the command then applies.
    /// Error cases:
    /// - as `apply_voted`
    pub(crate) fn apply_proposal(&mut self, voted: &VotedChange, events: &mut Events) -> Result<(), String> {
        let Progress::Done(result) = self.apply_voted(voted, &mut None, events, false) else {
            unreachable!("the live path walks every member in one call")
        };
        result
    }

    /// `apply_proposal`, the walk it starts kept in `walk`: one award a unit of an award's search for its advisory, or
    /// one holding a unit of the accrual before terms set at once, when `stepping`. Done with the outcome.
    /// Error cases:
    /// - as `take_proposal`
    /// - any error case of the command (`Engine::admin`), with the notices the vote's own replaces, or of
    ///   `Engine::check_award`, `Engine::set_award_cap` and `Engine::set_note_terms`
    /// - an award naming an advisory an approved award already names, compared without regard to ASCII case
    pub(crate) fn apply_voted(
        &mut self,
        voted: &VotedChange,
        walk: &mut Option<VotedWalk>,
        events: &mut Events,
        stepping: bool,
    ) -> Progress<Result<(), String>> {
        if walk.is_none() {
            let started = self.take_proposal(voted).and_then(|()| match &voted.command {
                AdminCommand::ApproveAward(approval) => {
                    self.check_award(approval).map(|()| Some(VotedWalk::Award(AwardScan::default())))
                }
                AdminCommand::SetAwardCap(cap) => self.set_award_cap(cap).map(|()| None),
                AdminCommand::SetNoteTerms(terms) => {
                    self.set_note_terms(terms, events).map(|walk| walk.map(VotedWalk::Terms))
                }
                command => self.admin(command, true, events).map(|()| None),
            });
            match started {
                Ok(Some(started)) => *walk = Some(started),
                Ok(None) => return Progress::Done(Ok(())),
                Err(reason) => return Progress::Done(Err(reason)),
            }
        }
        match (walk.as_mut().expect("set above"), &voted.command) {
            (VotedWalk::Award(scan), AdminCommand::ApproveAward(approval)) => {
                match self.find_advisory(&approval.advisory, scan, stepping) {
                    Progress::More => Progress::More,
                    Progress::Done(Some(id)) => {
                        Progress::Done(Err(format!("advisory {} already has award {id}", approval.advisory)))
                    }
                    Progress::Done(None) => {
                        self.queue_award(voted.proposal, approval, events);
                        Progress::Done(Ok(()))
                    }
                }
            }
            (VotedWalk::Terms(accrual), AdminCommand::SetNoteTerms(terms)) => {
                let Progress::Done(_) = self.accrue_holdings(accrual, stepping) else { return Progress::More };
                self.put_note_terms_in_force(terms, events);
                Progress::Done(Ok(()))
            }
            _ => unreachable!("a voted change walks for its own command"),
        }
    }

    /// Whether a passed change's walk can go on here, for `voted`, a command stamped `now`: its own command's, begun
    /// once its first unit took the proposal from those waiting, and a change of terms' accrual over the notes to now.
    pub(crate) fn admits_voted_walk(&self, voted: &VotedChange, walk: &VotedWalk, now: Millis) -> bool {
        if self.governance.pending.iter().any(|pending| pending.proposal == voted.proposal) {
            return false;
        }
        match (walk, &voted.command) {
            (VotedWalk::Award(_), AdminCommand::ApproveAward(_)) => self.protocol_version >= ProtocolVersion::V89,
            (VotedWalk::Terms(accrual), AdminCommand::SetNoteTerms(_)) => {
                self.protocol_version >= ProtocolVersion::V95 && self.admits_accrual(accrual, now)
            }
            _ => false,
        }
    }

    /// Takes the change `voted` names from those waiting, once its notice has run.
    /// Error cases:
    /// - before `V56`
    /// - no change waits under the proposal, or it waits with another command
    /// - its notice has not run
    /// - a `SetParams`, `UpsertMarket` or `RelistMarkets` whose baseline has moved since it was mirrored,
    ///   which it would otherwise undo, or a ceiling adoption while another waits, which it would replace
    fn take_proposal(&mut self, voted: &VotedChange) -> Result<(), String> {
        if self.protocol_version < ProtocolVersion::V56 {
            return Err(format!("parameter votes need protocol {:?}", ProtocolVersion::V56));
        }
        let at = self
            .governance
            .pending
            .iter()
            .position(|pending| pending.proposal == voted.proposal)
            .ok_or_else(|| format!("no change waits under proposal {}", voted.proposal))?;
        let pending = &self.governance.pending[at];
        if pending.command != voted.command {
            return Err(format!("proposal {} waits with another command", voted.proposal));
        }
        if pending.applies_at > self.now {
            return Err(format!("proposal {} applies from {}", voted.proposal, pending.applies_at));
        }
        let basis = pending.basis;
        self.governance.pending.remove(at);
        // It and every change after it, which moves up a place in the order they apply from.
        let moved: Vec<u64> = self.governance.pending[at..].iter().map(|change| change.proposal).collect();
        for proposal in moved.into_iter().chain([voted.proposal]) {
            self.record_relaid(Relaid::Pending(proposal));
        }
        if basis != self.basis_of(&voted.command) {
            return Err(format!("what proposal {} replaces changed after it passed; propose it again", voted.proposal));
        }
        if matches!(voted.command, AdminCommand::AdoptCloseSpreadCeiling { .. }) && self.pending_ceiling.is_some() {
            return Err("another close-spread ceiling adoption waits; propose it again once that applies".into());
        }
        Ok(())
    }
}
