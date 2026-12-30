//! The phases of the walks over the epoch closes, the senior notes, the binaries' settlement, a passed change, the
//! custody commands and a carried part's entries: each walk's state in `apply`'s locals, one member a unit in a
//! micro-step and run to its end in the live path.

use crate::admin::admin_event;
use crate::carry::CarryPart;
use crate::command::{AdminCommand, Command};
use crate::engine::Engine;
use crate::machine::{Flow, Progress, Run};
use crate::notes::{NotesSettle, TermsChange};
use crate::protocol::ProtocolVersion;
use crate::staking::StakingClose;

impl Engine {
    /// From `V95` the notes accrue to each epoch's end passed and take any terms due, before any close (`notes`), one
    /// holding a unit; from `V100` a command past more epochs than the bound accrues its share and closes nothing, and
    /// is deferred later.
    pub(super) fn notes_settle(&mut self, run: &mut Run<'_>) -> Flow {
        let settle = run.program.locals.notes.get_or_insert_with(|| NotesSettle::before(self));
        let Progress::Done(behind) = self.settle_notes(settle, &mut run.events, run.stepping) else {
            return Flow::More;
        };
        let locals = &mut run.program.locals;
        locals.notes = None;
        locals.notes_behind = behind;
        locals.staking_activation = run.cmd.cmd.changes_staking_reserves(self.protocol_version);
        Flow::Next
    }

    /// Closes the staking epochs ended, unless the command changes the reserves or the notes are behind, one account,
    /// award or staker a unit.
    pub(super) fn staking_close(&mut self, run: &mut Run<'_>) -> Flow {
        let locals = &mut run.program.locals;
        if locals.staking_activation || locals.notes_behind {
            return Flow::Next;
        }
        let close = locals.staking.get_or_insert_with(StakingClose::default);
        let Progress::Done(()) = self.close_epochs(close, &mut run.events, run.stepping) else { return Flow::More };
        run.program.locals.staking = None;
        Flow::Next
    }

    /// From `V95`, the senior notes' terms whose wait has run, once every holding has accrued to their time, one a unit.
    pub(super) fn note_terms(&mut self, run: &mut Run<'_>) -> Flow {
        if self.protocol_version < ProtocolVersion::V95 || self.notes.is_none() {
            return Flow::Next;
        }
        let change = run.program.locals.note_terms.get_or_insert_with(|| TermsChange::by(self.now));
        let Progress::Done(_) = self.change_waiting_terms(change, &mut run.events, run.stepping) else {
            return Flow::More;
        };
        run.program.locals.note_terms = None;
        Flow::Next
    }

    /// From `V107` the binaries past their expiry settle, from `V109` in `Tick`s only, one holder a unit, then the next
    /// ladders list.
    pub(super) fn binaries(&mut self, run: &mut Run<'_>) -> Flow {
        let locals = &mut run.program.locals;
        if locals.binaries.is_none() {
            locals.binaries = self.open_binary_settlement(&run.cmd.cmd);
        }
        if let Some(settlement) = locals.binaries.as_mut() {
            let Progress::Done(()) = self.settle_binaries(settlement, &mut run.events, run.stepping) else {
                return Flow::More;
            };
            run.program.locals.binaries = None;
        }
        self.list_binaries(&mut run.events);
        Flow::Next
    }

    /// A passed change's own walk, one member a unit (`Engine::apply_voted`), then the walks its action set off before
    /// its outcome; `None` for any other command, for one answered or refused before it acts, and once its action's
    /// walks are under way.
    pub(super) fn voted_dispatch(&mut self, run: &mut Run<'_>) -> Option<Flow> {
        let Command::ApplyProposal(voted) = &run.cmd.cmd else { return None };
        let refused =
            self.protocol_version >= ProtocolVersion::V114 && run.cmd.cmd.input_breach(self.protocol_version).is_some();
        if !run.program.work.is_empty() || run.program.locals.early_outcome.is_some() || refused {
            return None;
        }
        let (walk, events, stepping) = (&mut run.program.locals.voted, &mut run.events, run.stepping);
        let (progress, walks) = self.collecting_walks(|engine| engine.apply_voted(voted, walk, events, stepping));
        let Progress::Done(result) = progress else {
            assert!(walks.is_empty(), "a passed change's action applies once its walk is done");
            return Some(Flow::More);
        };
        run.program.locals.voted = None;
        // An activation's outcome follows its migration's steps (`Engine::dispatch_activation`).
        if self.migration.is_some() {
            return Some(self.dispatch_activation(run));
        }
        let Some(task) = self.admin_outcome(result, walks, true, &mut run.events) else { return Some(Flow::Next) };
        run.program.work.tasks.push(task);
        Some(self.walk_phase(run, |_, _| None))
    }

    /// A finalised frontier's advance, a reorganisation's moves and a carried part's entries, each its own walk one
    /// member a unit (`Engine::custody_walk` and `carry_part`); `None` for any other command, and for one answered or
    /// refused before it acts.
    pub(super) fn custody_dispatch(&mut self, run: &mut Run<'_>) -> Option<Flow> {
        let walked = match &run.cmd.cmd {
            Command::CustodyFinalised(_) | Command::CustodyReorganisation { .. } => true,
            Command::Admin(AdminCommand::CarryState(part)) => part.has_entries(),
            _ => false,
        };
        let locals = &run.program.locals;
        let under_way = locals.frontier.is_some() || locals.reorganisation.is_some() || locals.carry.is_some();
        let refused = || {
            self.protocol_version >= ProtocolVersion::V114 && run.cmd.cmd.input_breach(self.protocol_version).is_some()
        };
        if !walked || (!under_way && (!run.program.work.is_empty() || locals.early_outcome.is_some() || refused())) {
            return None;
        }
        Some(match &run.cmd.cmd {
            Command::CustodyFinalised(_) | Command::CustodyReorganisation { .. } => self.custody_walk(run),
            Command::Admin(cmd @ AdminCommand::CarryState(part)) => self.carry_part(cmd, part, run),
            _ => unreachable!("only the walked commands pass above"),
        })
    }

    /// A finalised frontier's advance (`Engine::advance_frontier`), one receipt a unit, or a reorganisation's moves
    /// (`Engine::reorganise`), one move, plan or account a unit, when stepping.
    fn custody_walk(&mut self, run: &mut Run<'_>) -> Flow {
        let (locals, events, stepping) = (&mut run.program.locals, &mut run.events, run.stepping);
        let done = match &run.cmd.cmd {
            Command::CustodyFinalised(checkpoint) => {
                let done = self.advance_frontier(*checkpoint, &mut locals.frontier, events, stepping);
                if let Progress::Done(()) = done {
                    locals.frontier = None;
                }
                done
            }
            Command::CustodyReorganisation { moves } => {
                let done = self.reorganise(moves, &mut locals.reorganisation, events, stepping);
                if let Progress::Done(()) = done {
                    locals.reorganisation = None;
                }
                done
            }
            _ => unreachable!("only custody walks dispatch here"),
        };
        match done {
            Progress::More => {
                // A change the walk's unit made waits for the refresh at the dispatch's end, in the continuation.
                locals.terms_stale |= std::mem::take(&mut self.terms_stale);
                Flow::More
            }
            Progress::Done(()) => Flow::Next,
        }
    }

    /// A carried part's entries (`Engine::carry_entries`), one checked, then one added, a unit when stepping, after the
    /// checks every admin command the node sequences meets. A part sets off no walk, so its outcome follows its entries.
    fn carry_part(&mut self, cmd: &AdminCommand, part: &CarryPart, run: &mut Run<'_>) -> Flow {
        let walk = &mut run.program.locals.carry;
        if walk.is_none() {
            let bounds = || if self.protocol_version >= ProtocolVersion::V114 { cmd.check_bounds() } else { Ok(()) };
            if let Err(reason) = self.unsigned_admin_refusal(cmd).and_then(|()| bounds()) {
                run.events.push(admin_event(Err(reason)));
                return Flow::Next;
            }
        }
        let Some(Progress::Done(result)) = self.carry_entries(part, false, walk, run.stepping) else {
            return Flow::More;
        };
        *walk = None;
        run.events.push(admin_event(result));
        Flow::Next
    }

    /// The end of a command's dispatch: the exit terms' refresh its custody changes call for (`Engine::refresh_terms`),
    /// then the repayment its credit started (`Engine::repay_write_off`), each one step a unit when stepping.
    pub(super) fn custody_tail(&mut self, run: &mut Run<'_>) -> Flow {
        let locals = &mut run.program.locals;
        self.terms_stale |= std::mem::take(&mut locals.terms_stale);
        if let Some(started) = self.start_terms_refresh() {
            locals.terms = Some(started);
        }
        if let Some(started) = self.deferred_repayment.take() {
            locals.repayment = Some(started);
        }
        if let Some(refresh) = locals.terms.as_mut() {
            let Progress::Done(()) = self.refresh_terms(refresh, run.stepping) else { return Flow::More };
            run.program.locals.terms = None;
        }
        if let Some(repayment) = run.program.locals.repayment.as_mut() {
            let Progress::Done(()) = self.repay(repayment, &mut run.events, run.stepping) else { return Flow::More };
            run.program.locals.repayment = None;
        }
        Flow::Next
    }
}
