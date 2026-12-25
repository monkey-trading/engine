//! The phases of the walks over the epoch closes, the senior notes and the binaries' settlement: each walk's state in
//! `apply`'s locals, one member a unit in a micro-step and run to its end in the live path.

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
}
