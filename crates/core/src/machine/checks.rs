//! Whether a continuation is one a unit resumes from (`Continuation::well_formed`).

use crate::machine::stream::Segment;
use crate::machine::work::Task;
use crate::machine::{CommandInput, Continuation, Cursor, ENTRY_CHUNK, Phase, is_admin};
use crate::notes::MAX_PAYMENTS_PER_COMMAND;
use crate::withdrawal::MAX_WITHDRAWAL_APPROVALS_PER_COMMAND;

impl Continuation {
    /// Whether a unit can resume from this continuation over `input`: one frame, the halt only at `Finish`, the
    /// input read within its chunks, each pending input segment within the input, each walk's cursor of its phase's
    /// kind and within what it walks, an emission close within its budget and with weights an accumulator `push`
    /// builds commits, each other walk under way only in its own phase, an admin command's last event held back
    /// exactly from its first phase to the stress refresh, the accounts a fill touched as sets' trees commit them with
    /// none noted before the command begins and those a check walks held exactly while it counts them, the phase's
    /// nested walks ones a unit resumes from (`work::Work::fits`), the first the walk its command sets off
    /// (`work::Work::runs_for`) and none while a walk of the dispatch's own is under way (`Locals::dispatch_walk`), a
    /// multi-order's events held only while its legs are under way, an activation's migration alone and where its
    /// command applies it (`Continuation::migration_fits`), every count far from overflow, and from `V120` the horizon
    /// guard's part (`Continuation::horizon_fits`).
    pub(in crate::machine) fn well_formed(&self, input: &CommandInput) -> bool {
        let [frame] = self.program.frames.as_slice() else { return false };
        let bounded = |at: u64, bound: usize| at.checked_add(frame.left) == Some(bound as u64);
        let cursor_fits = match (frame.phase, frame.cursor) {
            (_, None) => true,
            (Phase::EmissionWeigh | Phase::ToxicityClamp, Some(Cursor::Account(_))) => true,
            (Phase::StressMarkets, Some(Cursor::Market(_))) => frame.left > 0,
            (Phase::EmissionAllocate, Some(Cursor::Index(at))) => {
                self.program.locals.emission.as_ref().is_some_and(|close| at <= close.weights.len())
            }
            (Phase::Withdrawals, Some(Cursor::Index(at))) => bounded(at, MAX_WITHDRAWAL_APPROVALS_PER_COMMAND),
            (Phase::NotePayments, Some(Cursor::Index(at))) => bounded(at, MAX_PAYMENTS_PER_COMMAND),
            _ => false,
        };
        let segments_fit = self.stream.pending.iter().all(|segment| match segment {
            Segment::Bytes(_) => true,
            Segment::Input { at, len } => at.checked_add(*len).is_some_and(|end| end <= input.bytes().len() as u64),
        });
        let read_fits = self.read < input.chunks() || (self.read == input.chunks() && frame.phase != Phase::Input);
        // The weight the allocation takes next, which the engine holds, is the engine's to check (`Engine::admits`); a
        // weighing unit appends a weight to the accumulator, which must have room for it.
        let emission_fits = self.program.locals.emission.as_ref().is_none_or(|close| {
            let room = frame.phase != Phase::EmissionWeigh || !close.weights.is_full();
            close.weights.well_formed() && room && close.allocatable(None)
        });
        // An admin command holds its last event back from its first phase's first unit until the stress refresh takes
        // it: a `Begin` taking waiting elections has had that unit (`Continuation::begun`).
        let earlier = &self.stream.earlier;
        let held_back = is_admin(&input.sequenced().cmd) && self.begun() && frame.phase <= Phase::StressBegin;
        let hold_fits = earlier.hold_back == held_back && (earlier.held.is_none() || earlier.hold_back);
        let filled = &self.filled_accounts;
        let checked = self.program.work.tasks.iter().find_map(|task| match task {
            Task::FilledCheck(check) => Some(check.count),
            _ => None,
        });
        let fills_fit = filled.noted.well_formed()
            && filled.checking.well_formed()
            && (filled.noted.is_empty() || frame.phase > Phase::Begin)
            && checked.map_or(filled.checking.is_empty(), |count| count == filled.checking.count);
        let walks_fit = self.program.locals.walks_fit(frame.phase, &input.sequenced().cmd);
        // The phase's walks are ones it starts, each waiting on the next, the last one a unit ends at; only a
        // multi-order's command runs its legs.
        let work = &self.program.work;
        let work_fits = work.fits(frame.phase, earlier.group.is_some())
            && work.runs_for(frame.phase, &input.sequenced().cmd)
            && (!self.program.locals.dispatch_walk() || work.is_empty());
        let migration_fits = self.migration_fits(frame.phase, input.sequenced());
        // Every count a unit moves on stays far from overflow, and the open chunk within its 64 KiB.
        let counts_fit = [self.units, self.stream.events, self.digest.len].iter().all(|count| *count < u64::MAX / 2)
            && self.digest.in_chunk <= (ENTRY_CHUNK as u64).min(self.digest.len);
        cursor_fits
            && segments_fit
            && read_fits
            && emission_fits
            && counts_fit
            && hold_fits
            && fills_fit
            && walks_fit
            && work_fits
            && migration_fits
            && self.horizon_fits(frame.phase)
            && (self.halted.is_none() || frame.phase == Phase::Finish)
    }

    /// Whether the command's first phase has had its first unit: it is past `Begin`, or `Begin` is taking the elections
    /// waiting behind the last, which its first unit started.
    pub(in crate::machine) fn begun(&self) -> bool {
        let phase = self.program.phase();
        Phase::Begin < phase || (phase == Phase::Begin && self.program.locals.elections.is_some())
    }
}
