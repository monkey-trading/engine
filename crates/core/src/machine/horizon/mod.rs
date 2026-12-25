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
//! full and sparse execution decide alike. A unit that would start at the horizon less its reserve is the return:
//! it restores the point and runs the deferral or the refusal, and the drains and the halt after it fit the
//! reserve.
//!
//! `Engine::apply` counts no unit. A bound from the engine's full state (`bound`) says when a command could take a
//! sixteenth of the horizon, and only then is the command counted first, unit by unit on a copy of the engine,
//! and run with the verdict the count gives. A bound short of the actual count by less than sixteen times
//! changes no outcome, as no command short of a sixteenth of the horizon reaches it; the bound decides what
//! `apply` spends, never what it does. `Engine::step` likewise keeps the engine's state at a restore point only
//! where the bound says the room could run out.

mod bound;

use std::collections::BTreeSet;

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use crate::command::Sequenced;
use crate::derived::DerivedOutput;
use crate::engine::Engine;
use crate::event::Event;
use crate::machine::stream::Stream;
use crate::machine::{CommandInput, Continuation, EntryDigest, Phase, Program};
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, Millis};

/// The most units a command's trace may take, `M_max`: 2^32, eight 16-way levels of a dispute's dissection. A
/// `short-horizon` build, for development stacks only, takes 2^9.
pub const TRACE_HORIZON: u64 = if cfg!(feature = "short-horizon") { 1 << 9 } else { 1 << 32 };
/// The units kept back for a command's end, `R`: 2^12, past the rest of its input (256 chunks under the size cap),
/// the refusal's event and the halt. A `short-horizon` build keeps 2^5.
pub const TRACE_RESERVE: u64 = if cfg!(feature = "short-horizon") { 1 << 5 } else { 1 << 12 };

/// The horizon an engine runs to: the release's, or one a test sets (`Engine::set_horizon`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Horizon {
    /// The most units a command's trace may take.
    pub units: u64,
    /// The units kept back for a command's end.
    pub reserve: u64,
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

impl Default for Horizon {
    /// The release's horizon.
    fn default() -> Self {
        Self::RELEASE
    }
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
}

/// Where a command whose units reached the horizon less its reserve goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Back to INIT, refused; `boundary` names a catch-up's first boundary, which reached it alone.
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

impl Restore {
    /// The restore point `continuation` stands at, with `root` the state's root there.
    fn at(continuation: &Continuation, root: B256) -> Self {
        Self {
            root,
            digest: continuation.digest.clone(),
            stream: continuation.stream.clone(),
            program: continuation.program.clone(),
            filled_accounts: continuation.filled_accounts.clone(),
        }
    }

    /// Whether a unit may resume from this point: one frame at `phase`, nothing pending in the stream and, at a
    /// boundary's start, a timeline past its first boundary and no deferral named yet.
    pub(crate) fn well_formed(&self, phase: Phase) -> bool {
        let [frame] = self.program.frames.as_slice() else { return false };
        let started = self.program.locals.timeline.as_ref().map_or(0, |walk| walk.started);
        frame.phase == phase
            && frame.cursor.is_none()
            && frame.left == 0
            && self.stream.pending.is_empty()
            && self.program.locals.defer_at.is_none()
            && (phase != Phase::Timeline || started >= 1)
            && (phase != Phase::Begin || (started == 0 && self.filled_accounts.is_empty()))
    }
}

impl Continuation {
    /// Whether the next unit returns to a restore point: the guard is on and has not fired, and the units have
    /// reached the horizon less its reserve.
    pub(crate) fn guard_due(&self, horizon: Horizon) -> bool {
        self.halted.is_none()
            && self.guard.as_ref().is_some_and(|guard| !guard.fired)
            && self.units >= horizon.guard_at()
    }

    /// Where the command goes from here, and whether it first returns to the latest boundary's restore point.
    /// At the start of a boundary past the first, nothing of it has run, so the command defers there in place.
    /// Inside the latest boundary are its unit and the drains of its events, which follow the unit that ended the
    /// timeline too.
    pub(crate) fn verdict(&self) -> (Verdict, bool) {
        let walk = self.program.locals.timeline.as_ref();
        let started = walk.map_or(0, |walk| walk.started);
        let phase = self.program.phase();
        let drained = self.stream.pending.is_empty();
        if phase == Phase::Timeline && started >= 1 && drained {
            return (Verdict::Defer { boundary: started + 1 }, false);
        }
        let in_boundary = phase == Phase::Timeline || (Phase::Timeline.next() == Some(phase) && !drained);
        match started {
            0 => (Verdict::Refuse { boundary: None }, false),
            1 if in_boundary => (Verdict::Refuse { boundary: walk.and_then(|walk| walk.first) }, false),
            1 => (Verdict::Refuse { boundary: None }, false),
            boundary => (Verdict::Defer { boundary }, true),
        }
    }

    /// Takes up the restore point `point`, leaving the units and the guard as they are.
    fn resume_from(&mut self, point: Restore) {
        self.digest = point.digest;
        self.stream = point.stream;
        self.program = point.program;
        self.filled_accounts = point.filled_accounts;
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

    /// From `V115`, the verdict on `sequenced` when the bound says its trace could take a sixteenth of the horizon:
    /// counted unit by unit on a copy of this engine. `None` when it is not counted, or fits.
    pub(crate) fn foresee(&mut self, sequenced: &Sequenced) -> Option<Verdict> {
        self.trace_units = None;
        if self.protocol_version < ProtocolVersion::V115 || self.trace_bound(sequenced) < self.horizon.near() {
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
        loop {
            if continuation.guard_due(copy.horizon) {
                return (continuation.units, Some(continuation.verdict().0));
            }
            if continuation.halted.is_some() {
                return (continuation.units, None);
            }
            // The copy holds this engine's state, at which `apply` checked the command's seq and stamp: each unit it
            // takes, `apply` takes.
            continuation =
                copy.unit(continuation, &input, Mode::Count).expect("the copy takes every unit apply takes").0;
        }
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

    /// At the start of a catch-up boundary past the first, moves the guard's boundary restore point here, keeping
    /// the state where the bound from here says the room could run out.
    pub(crate) fn keep_boundary(&mut self, continuation: &mut Continuation, mode: Mode, input: &CommandInput) {
        if continuation.guard.is_none() {
            return;
        }
        let point = Restore::at(continuation, self.restore_root(mode));
        if let Some(guard) = continuation.guard.as_mut() {
            guard.boundary = Some(point);
        }
        let bound = continuation.units.saturating_add(self.trace_bound(input.sequenced()));
        self.restore_states.boundary =
            (mode == Mode::Prove && bound >= self.horizon.guard_at()).then(|| self.encode_state());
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
    ) -> Result<(Option<u64>, Option<Event>), crate::machine::StepError> {
        let (verdict, restore) = continuation.verdict();
        let guard = continuation.guard.as_mut().expect("a guard due is on");
        guard.fired = true;
        let point = match verdict {
            Verdict::Refuse { .. } => Some((guard.init.clone(), self.restore_states.init.take())),
            Verdict::Defer { .. } if restore => {
                let point = guard.boundary.clone().expect("a timeline past its first boundary keeps its latest");
                Some((point, self.restore_states.boundary.take()))
            }
            Verdict::Defer { .. } => None,
        };
        let restored = match point {
            Some((point, state)) => {
                let state = state.ok_or(crate::machine::StepError::Unrestorable)?;
                self.restore_state(&state);
                let released = point.stream.events;
                continuation.resume_from(point);
                Some(released)
            }
            None => None,
        };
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
