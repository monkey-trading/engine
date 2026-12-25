//! The dispute's horizon. A dispute dissects a command's micro-steps 16 ways for eight levels, so from `V115` every
//! command's trace fits `TRACE_HORIZON` units. A command whose units reach the horizon less `TRACE_RESERVE`, the
//! units kept for its end, returns to a restore point:
//!
//! - a catch-up inside one of its boundaries but the first, or past the last of two or more, returns to the start
//!   of that boundary, or of its last, and is deferred there (`Event::CatchUpDeferred`), so the next command goes
//!   on from that boundary;
//! - a catch-up inside its first boundary returns to INIT and is refused naming that boundary, which no deferral
//!   moves past, and the node halts sequencing;
//! - any other command returns to INIT and is refused (`Event::TraceHorizonRefused`).
//!
//! The continuation holds the restore points, the root and the continuation's stream, digest, place and filled
//! accounts at INIT and at the latest boundary's start (`Guard`), and the guard reads only them and the units, so
//! full and sparse execution decide alike. A deferral checks the accounts the boundaries before it filled, so a
//! boundary's point keeps room for that check, `TAIL_UNITS_PER_FILLED_ACCOUNT` units a filled account: the point is
//! kept only where the units so far leave that room below the horizon less its reserve, and the guard is due that
//! much earlier while it is the latest. A unit at which the guard is due is the return: it restores the point and
//! runs the deferral or the refusal, and the drains and the halt after it fit the reserve and the point's room.
//!
//! `Engine::apply` counts no unit. A bound from the engine's full state (`bound`) says when a command could take a
//! sixteenth of the horizon, and only then is the command counted first, unit by unit on a copy of the engine,
//! and run with the verdict the count gives, so the bound decides what `apply` spends, never what it does.
//! `Engine::step` keeps the engine's state at a restore point only where the bound says the room could run out,
//! and `catch_up_pending` asks for `Tick`s first only where it says a deferral could fall, so the bound must never
//! fall below the actual count, which the tests hold it to.

mod bound;

use std::collections::BTreeSet;

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use crate::command::Sequenced;
use crate::derived::DerivedOutput;
use crate::engine::Engine;
use crate::event::Event;
use crate::machine::stream::Stream;
use crate::machine::{CommandInput, Continuation, EntryDigest, Phase, Program, StepError, Unit};
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, Millis};

/// The most units a command's trace may take, `M_max`: 2^32, eight 16-way levels of a dispute's dissection. A
/// `short-horizon` build, for development stacks only, takes 2^8.
pub const TRACE_HORIZON: u64 = if cfg!(feature = "short-horizon") { 1 << 8 } else { 1 << 32 };
/// The units kept back for a command's end, `R`: 2^12, past the rest of its input (256 chunks under the size cap),
/// the refusal's event and the halt. A `short-horizon` build keeps 2^4.
pub const TRACE_RESERVE: u64 = if cfg!(feature = "short-horizon") { 1 << 4 } else { 1 << 12 };
/// The units a deferral's check of one account a fill touched may take: its close-out of at most 256 positions, a
/// step each, and of its bets, with the drains of their events. A `short-horizon` build keeps 4.
pub const TAIL_UNITS_PER_FILLED_ACCOUNT: u64 = if cfg!(feature = "short-horizon") { 4 } else { 4_096 };

/// The horizon an engine runs to: the release's, or one a test sets (`Engine::set_horizon`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Horizon {
    /// The most units a command's trace may take.
    pub units: u64,
    /// The units kept back for a command's end.
    pub reserve: u64,
}

/// What the continuation holds for the horizon guard, from the command's first phase under `V115`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Guard {
    /// INIT: the root before the command and the continuation as its input left it.
    pub(crate) init: Restore,
    /// The start of the latest catch-up boundary after the first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) boundary: Option<Restore>,
    /// Whether the command has returned to a restore point, after which it only drains and halts.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) fired: bool,
}

/// A restore point: the state root there, and the continuation's digest, stream, place and filled accounts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Restore {
    pub(crate) root: B256,
    pub(crate) digest: EntryDigest,
    #[serde(default)]
    pub(crate) stream: Stream,
    pub(crate) program: Program,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) filled_accounts: BTreeSet<AccountId>,
    /// The room a deferral from here keeps for checking the filled accounts (`TAIL_UNITS_PER_FILLED_ACCOUNT`).
    #[serde(default, skip_serializing_if = "crate::machine::is_zero")]
    pub(crate) tail: u64,
}

/// Where a command whose units reached the horizon less its reserve goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Back to INIT, refused; `boundary` names the first boundary of a catch-up that cannot be deferred past it.
    Refuse { boundary: Option<Millis> },
    /// Deferred at the start of the catch-up's `boundary`-th boundary, counted from one.
    Defer { boundary: u64 },
}

/// The engine's state at the restore points `Engine::step` may return to, encoded, where the bound kept it.
#[derive(Debug, Default)]
pub(crate) struct RestoreStates {
    pub(crate) init: Option<Vec<u8>>,
    pub(crate) boundary: Option<Vec<u8>>,
}

/// How a unit runs: proving, as `Engine::step` does, or counting, as `apply`'s count does, with no root at a restore
/// point, no state kept there and no reads recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Prove,
    Count,
}

/// Which restore point a state is kept for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Init,
    Boundary,
}

impl Default for Horizon {
    /// The release's horizon.
    fn default() -> Self {
        Self::RELEASE
    }
}

impl Horizon {
    /// The release's horizon.
    pub const RELEASE: Self = Self { units: TRACE_HORIZON, reserve: TRACE_RESERVE };

    /// The units at which a command returns to a restore point: the horizon less its reserve.
    pub const fn guard_at(self) -> u64 {
        self.units - self.reserve
    }

    /// A sixteenth of the horizon: the units past which the node warns, and the bound from which `apply` counts.
    pub const fn near(self) -> u64 {
        self.units >> 4
    }
}

impl Restore {
    /// The restore point `continuation` stands at, with `root` the state's root there.
    fn at(continuation: &Continuation, root: B256) -> Self {
        let filled = continuation.filled_accounts.len() as u64;
        Self {
            root,
            digest: continuation.digest.clone(),
            stream: continuation.stream.clone(),
            program: continuation.program.clone(),
            filled_accounts: continuation.filled_accounts.clone(),
            tail: filled.saturating_mul(TAIL_UNITS_PER_FILLED_ACCOUNT),
        }
    }

    /// The boundaries the timeline had started at this point.
    pub(crate) fn started(&self) -> u64 {
        self.program.locals.timeline.as_ref().map_or(0, |walk| walk.started)
    }

    /// Whether a unit may resume from this point: one frame at `phase`, nothing pending in the stream and no
    /// deferral named yet, and at a boundary's start a timeline stopped before a boundary past its first.
    pub(crate) fn well_formed(&self, phase: Phase) -> bool {
        let [frame] = self.program.frames.as_slice() else { return false };
        let walk = self.program.locals.timeline.as_ref();
        let between = walk.is_some_and(|walk| walk.between && walk.started >= 1);
        let counted =
            walk.is_none_or(|walk| walk.started < u64::MAX / 2 && walk.walked <= walk.started && walk.first.is_some());
        counted
            && frame.phase == phase
            && frame.cursor.is_none()
            && frame.left == 0
            && self.stream.pending.is_empty()
            && self.program.locals.defer_at.is_none()
            && (phase != Phase::Timeline || between)
            && (phase != Phase::Begin || (walk.is_none() && self.filled_accounts.is_empty()))
            && self.tail == (self.filled_accounts.len() as u64).saturating_mul(TAIL_UNITS_PER_FILLED_ACCOUNT)
    }
}

impl Continuation {
    /// Whether the command stands at the start of a catch-up boundary past its first: the timeline stopped before
    /// the boundary it takes next, and nothing waits to be drained.
    pub(crate) fn at_boundary_start(&self) -> bool {
        self.program.phase() == Phase::Timeline
            && self.program.locals.timeline.as_ref().is_some_and(|walk| walk.between)
            && self.stream.pending.is_empty()
    }

    /// Whether a boundary's point kept here would leave the room its deferral keeps below the horizon less its
    /// reserve: recorded at the guard's threshold or before it, the point's return, its room and the end fit.
    pub(crate) fn point_fits_here(&self, horizon: Horizon) -> bool {
        let tail = (self.filled_accounts.len() as u64).saturating_mul(TAIL_UNITS_PER_FILLED_ACCOUNT);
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
    /// horizon inside its boundaries, whose units and the drains of their events follow the unit that ended the
    /// timeline too, or past two or more, is refused naming its first boundary; any other command is refused.
    pub(crate) fn verdict(&self) -> (Verdict, bool) {
        let walk = self.program.locals.timeline.as_ref();
        let started = walk.map_or(0, |walk| walk.started);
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
            _ => (Verdict::Refuse { boundary: walk.and_then(|walk| walk.first) }, false),
        }
    }

    /// Takes up the restore point `point`, leaving the units and the guard as they are.
    fn resume_from(&mut self, point: Restore) {
        self.digest = point.digest;
        self.stream = point.stream;
        self.program = point.program;
        self.filled_accounts = point.filled_accounts;
    }

    /// The restore point the next return would take up and the slot its state is kept in: none when it would defer
    /// where it stands.
    fn return_point(&self) -> Option<(&Restore, Slot)> {
        let guard = self.guard.as_ref().filter(|guard| !guard.fired)?;
        match self.verdict() {
            (Verdict::Refuse { .. }, _) => Some((&guard.init, Slot::Init)),
            (Verdict::Defer { .. }, true) => guard.boundary.as_ref().map(|point| (point, Slot::Boundary)),
            (Verdict::Defer { .. }, false) => None,
        }
    }
}

impl Engine {
    /// The horizon this engine runs to.
    pub fn horizon(&self) -> Horizon {
        self.horizon
    }

    /// Sets the horizon this engine runs to, for tests that run commands past a small one.
    #[doc(hidden)]
    pub fn set_horizon(&mut self, horizon: Horizon) {
        self.horizon = horizon;
    }

    /// The units the last command `apply` ran took, when it counted them: from `V115`, when the bound said they could
    /// reach a sixteenth of the horizon. For a command that returned to a restore point, the units it reached.
    pub fn trace_units(&self) -> Option<u64> {
        self.trace_units
    }

    /// The fewest units at which the guard can be due: the horizon less its reserve, less the room a boundary's point
    /// keeps when every account is one a fill touched.
    pub(crate) fn guard_floor(&self) -> u64 {
        let room = (self.accounts.len() as u64).saturating_mul(TAIL_UNITS_PER_FILLED_ACCOUNT);
        self.horizon.guard_at().saturating_sub(room)
    }

    /// Whether `apply` counts a command whose bound is `bound`: one that could take a sixteenth of the horizon, or
    /// reach the fewest units the guard can be due at.
    pub(crate) fn counts(&self, bound: u64) -> bool {
        bound >= self.horizon.near().min(self.guard_floor())
    }

    /// From `V115`, the verdict on `sequenced` when the bound says its trace could take a sixteenth of the horizon:
    /// counted unit by unit on a copy of this engine. `None` when it is not counted, or fits.
    pub(crate) fn foresee(&mut self, sequenced: &Sequenced) -> Option<Verdict> {
        self.trace_units = None;
        if self.protocol_version < ProtocolVersion::V115 || !self.counts(self.trace_bound(sequenced)) {
            return None;
        }
        let (units, verdict) = self.count(sequenced);
        self.trace_units = Some(units);
        verdict
    }

    /// The units `sequenced` takes from this state, counted on a copy of the engine, up to where the guard returns it
    /// to a restore point: for tests that hold the bound to the count.
    #[doc(hidden)]
    pub fn count_units(&self, sequenced: &Sequenced) -> u64 {
        self.count(sequenced).0
    }

    /// Counts `sequenced`'s units on a copy of this engine to its halt, or to the guard and the verdict there.
    fn count(&self, sequenced: &Sequenced) -> (u64, Option<Verdict>) {
        let mut copy = self.trace_copy();
        let input = CommandInput::new(sequenced.clone(), None);
        let mut continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), false);
        while continuation.halted.is_none() {
            // The copy holds this engine's state, at which `apply` checked the command's seq and stamp: each unit it
            // takes, `apply` takes.
            match copy.unit(continuation, &input, Mode::Count).expect("the copy takes every unit apply takes") {
                Unit::Ran(next, _) => continuation = next,
                Unit::Due(at, verdict) => return (at.units, Some(verdict)),
            }
        }
        (continuation.units, None)
    }

    /// The refusal of the command at `seq` from its INIT state: the command's seq taken and nothing else changed.
    pub(crate) fn refuse_trace(&mut self, seq: u64, boundary: Option<Millis>) -> Event {
        self.derived = DerivedOutput::default();
        self.fill_times.clear();
        self.last_seq = Some(seq);
        Event::TraceHorizonRefused { horizon: self.horizon.units, boundary }
    }

    /// From `V115`, at a command's first phase, opens the guard at INIT, keeping the state where the bound says the
    /// room could run out.
    pub(crate) fn open_guard(&mut self, continuation: &mut Continuation, mode: Mode, input: &CommandInput) {
        if self.protocol_version < ProtocolVersion::V115 {
            return;
        }
        let root = self.restore_root(mode);
        continuation.guard = Some(Guard { init: Restore::at(continuation, root), boundary: None, fired: false });
        let room = self.trace_bound(input.sequenced()) < self.horizon.guard_at();
        self.restore_states = RestoreStates::default();
        if mode == Mode::Prove && !room {
            self.restore_states.init = Some(self.encode_state());
        }
    }

    /// At the start of a catch-up boundary past the first, moves the guard's boundary restore point here where the
    /// units so far leave the room a deferral from here keeps below the horizon less its reserve, keeping the state
    /// where the bound from here says the room could run out.
    pub(crate) fn keep_boundary(&mut self, continuation: &mut Continuation, mode: Mode, input: &CommandInput) {
        if continuation.guard.as_ref().is_none_or(|guard| guard.fired) {
            return;
        }
        if !continuation.point_fits_here(self.horizon) {
            return;
        }
        let tail = (continuation.filled_accounts.len() as u64).saturating_mul(TAIL_UNITS_PER_FILLED_ACCOUNT);
        let point = Restore::at(continuation, self.restore_root(mode));
        if let Some(guard) = continuation.guard.as_mut() {
            guard.boundary = Some(point);
        }
        // While this point is the latest, the guard is due at the horizon less its reserve, less the point's room.
        let bound = continuation.units.saturating_add(self.trace_bound(input.sequenced()));
        let due_at = self.horizon.guard_at().saturating_sub(tail);
        self.restore_states.boundary = (mode == Mode::Prove && bound >= due_at).then(|| self.encode_state());
    }

    /// Keeps `state`, this engine's encoding at the restore point the next unit of `continuation` returns to, for a
    /// step resumed on an engine rebuilt from the root alone, which keeps none: the witness of the root the
    /// continuation holds for the point.
    /// Error cases:
    /// - the next return takes up no restore point
    /// - `state` is not an engine's encoding whose root is the point's
    pub fn witness_restore(&mut self, continuation: &Continuation, state: &[u8]) -> Result<(), StepError> {
        // At a boundary's start the next unit first keeps its point here where there is room, and returns in place.
        if continuation.at_boundary_start() && continuation.point_fits_here(self.horizon) {
            return Err(StepError::NoRestorePoint);
        }
        let (point, slot) = continuation.return_point().ok_or(StepError::NoRestorePoint)?;
        let mut witness: Engine = serde_json::from_slice(state).map_err(|_| StepError::WitnessMismatch)?;
        if B256::from(witness.state_root()) != point.root {
            return Err(StepError::WitnessMismatch);
        }
        let kept = Some(state.to_vec());
        match slot {
            Slot::Init => self.restore_states.init = kept,
            Slot::Boundary => self.restore_states.boundary = kept,
        }
        Ok(())
    }

    /// The unit that returns to a restore point: it restores the point the verdict names, then refuses the command,
    /// or names the boundary the timeline's next unit defers it at, after which the command only drains and halts.
    /// Returns how many events the command had released at the point it returned to, and the refusal.
    /// Error cases:
    /// - the bound kept no state at the point, so the engine cannot stand there
    pub(crate) fn return_to_restore_point(
        &mut self,
        continuation: &mut Continuation,
        input: &CommandInput,
    ) -> Result<(Option<u64>, Option<Event>), StepError> {
        let (verdict, _) = continuation.verdict();
        let point = continuation.return_point().map(|(point, slot)| (point.clone(), slot));
        let restored = match point {
            Some((point, slot)) => {
                let kept = match slot {
                    Slot::Init => self.restore_states.init.take(),
                    Slot::Boundary => self.restore_states.boundary.take(),
                };
                let state = kept.ok_or(StepError::Unrestorable)?;
                self.restore_state(&state);
                let released = point.stream.events;
                continuation.resume_from(point);
                Some(released)
            }
            None => None,
        };
        continuation.guard.as_mut().expect("a guard due is on").fired = true;
        let refusal = match verdict {
            Verdict::Refuse { boundary } => {
                let event = self.refuse_trace(continuation.seq, boundary);
                continuation.program.finish();
                continuation.stream.queue(&event, input.bytes());
                Some(event)
            }
            Verdict::Defer { boundary } => {
                continuation.program.locals.defer_at = Some(boundary);
                None
            }
        };
        Ok((restored, refusal))
    }

    /// The root a restore point holds: the state's when proving, none when counting.
    fn restore_root(&mut self, mode: Mode) -> B256 {
        match mode {
            Mode::Prove => B256::from(self.state_root()),
            Mode::Count => B256::ZERO,
        }
    }

    /// This engine's encoding, which holds every part the root commits.
    fn encode_state(&self) -> Vec<u8> {
        // Every field is a map, list, string or integer.
        serde_json::to_vec(self).expect("the engine encodes")
    }

    /// Stands this engine at the state `state` encodes, rebuilding what a decoded engine lacks, at the same horizon.
    fn restore_state(&mut self, state: &[u8]) {
        let horizon = self.horizon;
        // The state is this engine's own encoding, kept at a restore point.
        *self = serde_json::from_slice(state).expect("a kept state decodes");
        self.horizon = horizon;
        self.rebuild_resting();
        self.restore_indexes();
    }

    /// A copy of this engine at its horizon, for `foresee`'s count.
    fn trace_copy(&self) -> Engine {
        let mut copy = Engine::default();
        copy.restore_state(&self.encode_state());
        copy.horizon = self.horizon;
        copy
    }
}

#[cfg(test)]
mod tests;
