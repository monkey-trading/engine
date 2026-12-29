//! What the horizon guard reads of a continuation: the corporate timeline's place and the boundaries it began, where
//! the guard is due and where the return goes, the restore point a boundary's start keeps, and whether the guard's part
//! of a continuation is one a unit resumes from.

use alloy_primitives::B256;

use crate::closeout::{FilledRoot, FilledRoots};
use crate::corporate::{Timeline, TimelineStage};
use crate::machine::horizon::{Horizon, Restore, Slot, TAIL_UNITS_PER_FILLED_ACCOUNT, Verdict};
use crate::machine::work::Task;
use crate::machine::{CommandInput, Continuation, ENTRY_CHUNK, EntryDigest, Phase};
use crate::types::Millis;

impl Continuation {
    /// The corporate timeline under way: the first walk of the timeline's phase.
    fn timeline(&self) -> Option<&Timeline> {
        match self.program.work.tasks.first() {
            Some(Task::Timeline(timeline)) if self.program.phase() == Phase::Timeline => Some(timeline),
            _ => None,
        }
    }

    /// How many boundaries the timeline has begun and when the first was: from the timeline under way, or once it is
    /// done from what it left.
    fn walked(&self) -> (u64, Option<Millis>) {
        match (self.timeline(), self.program.locals.timeline) {
            (Some(timeline), _) => (timeline.started, timeline.first),
            (None, Some(walk)) => (walk.started, Some(walk.first)),
            (None, None) => (0, None),
        }
    }

    /// How many corporate timeline boundaries the command has begun, for tests that place a horizon among them.
    #[doc(hidden)]
    pub fn boundaries_begun(&self) -> u64 {
        self.walked().0
    }

    /// Whether the command stands at the start of a catch-up boundary past its first: the timeline alone under way,
    /// stopped before the boundary it takes next, and nothing waits to be drained.
    pub(crate) fn at_boundary_start(&self) -> bool {
        self.program.work.tasks.len() == 1
            && self.timeline().is_some_and(|timeline| matches!(timeline.stage, TimelineStage::Next { .. }))
            && self.stream.pending.is_empty()
    }

    /// Whether a boundary's point kept here would leave the room its deferral keeps below the horizon less its
    /// reserve: recorded at the guard's threshold or before it, the point's return, its room and the end fit.
    pub(crate) fn point_fits_here(&self, horizon: Horizon) -> bool {
        let tail = self.filled_accounts.noted.count.saturating_mul(TAIL_UNITS_PER_FILLED_ACCOUNT);
        self.units.saturating_add(tail) <= horizon.guard_at()
    }

    /// Whether the next unit returns to a restore point: the guard is on and has not fired, and the units have
    /// reached the horizon less its reserve and the room the latest boundary's point keeps.
    pub(crate) fn guard_due(&self, horizon: Horizon) -> bool {
        let Some(guard) = self.guard.as_ref().filter(|guard| !guard.fired) else { return false };
        let room = guard.boundary.as_ref().map_or(0, |point| point.tail);
        self.halted.is_none() && self.units >= horizon.guard_at().saturating_sub(room)
    }

    /// Where the command goes from here, and whether it first returns to the latest boundary's restore point. With
    /// a boundary's point it defers there, in place when it stands there now. With none, a catch-up that reached the
    /// horizon inside its first boundary, which runs until a second begins and includes the timeline's search for it
    /// and the drains of its last unit's events, or that had begun two or more boundaries, is refused naming its
    /// first; any other command is refused.
    pub(crate) fn verdict(&self) -> (Verdict, bool) {
        let (started, first) = self.walked();
        if let Some(point) = self.guard.as_ref().and_then(|guard| guard.boundary.as_ref()) {
            let here = self.at_boundary_start() && point.started() == started;
            return (Verdict::Defer { boundary: point.started() + 1 }, !here);
        }
        let phase = self.program.phase();
        let in_boundary =
            phase == Phase::Timeline || (Phase::Timeline.next() == Some(phase) && !self.stream.pending.is_empty());
        match started {
            0 => (Verdict::Refuse { boundary: None }, false),
            1 if !in_boundary => (Verdict::Refuse { boundary: None }, false),
            _ => (Verdict::Refuse { boundary: first }, false),
        }
    }

    /// At the start of a catch-up boundary past the first, moves the guard's boundary restore point here, at the root
    /// `root` gives, where the units so far leave the room a deferral from here keeps below the horizon less its
    /// reserve. Returns whether it moved.
    pub(super) fn keep_point(&mut self, horizon: Horizon, root: impl FnOnce() -> B256) -> bool {
        if self.guard.as_ref().is_none_or(|guard| guard.fired) || !self.point_fits_here(horizon) {
            return false;
        }
        let point = Restore::at(self, root());
        if let Some(guard) = self.guard.as_mut() {
            guard.boundary = Some(point);
        }
        true
    }

    /// The root of the restore point the next unit, run on `input` from a state whose root is `here`, returns to and
    /// stands on: none when the guard is not due, or the unit defers where it stands. A unit at a boundary's start
    /// first keeps its point there where there is room, as `Engine::step` does.
    pub(crate) fn next_return(&self, horizon: Horizon, here: B256, input: &CommandInput) -> Option<B256> {
        self.next_return_point(horizon, here, input).map(|point| point.root)
    }

    /// The restore point `next_return` names the root of.
    pub(crate) fn next_return_point(&self, horizon: Horizon, here: B256, input: &CommandInput) -> Option<Restore> {
        if !self.well_formed(input) {
            return None;
        }
        let mut probe = self.clone();
        if probe.at_boundary_start() {
            probe.keep_point(horizon, || here);
        }
        if !probe.guard_due(horizon) {
            return None;
        }
        probe.return_point().map(|(point, _)| point.clone())
    }

    /// Takes up the restore point `point`, leaving the units and the guard as they are. No activation's migration or
    /// check of the accounts a fill touched is under way at a restore point.
    pub(super) fn resume_from(&mut self, point: Restore) {
        self.digest = point.digest;
        self.stream = point.stream;
        self.program = point.program;
        self.filled_accounts = FilledRoots { noted: point.filled_accounts, checking: FilledRoot::default() };
        self.migration = None;
    }

    /// The restore point the next return would take up and the slot its state is kept in: none when it would defer
    /// where it stands.
    pub(super) fn return_point(&self) -> Option<(&Restore, Slot)> {
        let guard = self.guard.as_ref().filter(|guard| !guard.fired)?;
        match self.verdict() {
            (Verdict::Refuse { .. }, _) => Some((&guard.init, Slot::Init)),
            (Verdict::Defer { .. }, true) => guard.boundary.as_ref().map(|point| (point, Slot::Boundary)),
            (Verdict::Defer { .. }, false) => None,
        }
    }

    /// Names `boundary` as the one at whose start the timeline under way defers the command: the return's deferral,
    /// which stands at a boundary's start.
    pub(super) fn defer_timeline_at(&mut self, boundary: u64) {
        let Some(Task::Timeline(timeline)) = self.program.work.tasks.first_mut() else {
            unreachable!("a deferral stands at a boundary's start, the timeline under way")
        };
        timeline.defer_at = Some(boundary);
    }

    /// Whether the guard's part of the continuation, at `phase`, is one a unit resumes from: what a finished timeline
    /// left only after its phase; a deferral named only by the return, at the start of the boundary after the one the
    /// timeline stands at; INIT's point once the command's first phase has had its first unit (`Continuation::begun`)
    /// and the latest boundary's the start of a boundary the timeline has reached until the guard fires; and once it
    /// fires, only the halt or, deferring, the timeline's phase.
    pub(in crate::machine) fn horizon_fits(&self, phase: Phase) -> bool {
        let left_fits = self
            .program
            .locals
            .timeline
            .is_none_or(|walk| phase > Phase::Timeline && (1..u64::MAX / 2).contains(&walk.started));
        let (started, _) = self.walked();
        let guard = self.guard.as_ref();
        let fired = guard.is_some_and(|guard| guard.fired);
        let deferring = self.timeline().and_then(|timeline| timeline.defer_at);
        let defer_fits = self.program.locals.defer_at.is_none()
            && deferring.is_none_or(|at| fired && started.checked_add(1) == Some(at));
        let guard_fits = guard.is_none_or(|guard| {
            let boundary_fits = guard.boundary.as_ref().is_none_or(|point| {
                point.well_formed(Phase::Timeline)
                    && digest_fits(&point.digest)
                    && (guard.fired || point.started() <= started)
            });
            self.begun()
                && guard.init.well_formed(Phase::Begin)
                && digest_fits(&guard.init.digest)
                && boundary_fits
                && (!guard.fired || phase == Phase::Finish || (phase == Phase::Timeline && deferring.is_some()))
        });
        left_fits && defer_fits && guard_fits
    }
}

/// Whether a restore point's digest stays far from overflow, its open chunk within its 64 KiB.
fn digest_fits(digest: &EntryDigest) -> bool {
    digest.len < u64::MAX / 2 && digest.in_chunk <= (ENTRY_CHUNK as u64).min(digest.len)
}
