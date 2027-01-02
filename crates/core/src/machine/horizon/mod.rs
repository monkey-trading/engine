//! The dispute's horizon. A dispute dissects a command's micro-steps 16 ways for eight levels, so from `V120` every
//! command's trace fits `TRACE_HORIZON` units. A command whose units reach the horizon less `TRACE_RESERVE`, the
//! units kept for its end, returns to a restore point:
//!
//! - a catch-up that kept a boundary's restore point returns to the latest one kept and is deferred there
//!   (`Event::CatchUpDeferred`), so the next command goes on from that boundary;
//! - a catch-up that kept none returns to INIT and is refused naming its first boundary, which no deferral moves
//!   past, when it reached the horizon inside that boundary, which runs until a second begins and includes the
//!   timeline's search for it and the drains of its last unit's events, or had begun two or more, and the node halts
//!   sequencing;
//! - any other command returns to INIT and is refused (`Event::TraceHorizonRefused`), taking its seq and changing
//!   nothing else.
//!
//! The continuation holds the restore points, the root and the continuation's stream, digest, place and filled
//! accounts, by their tree's root and count, at INIT and at the latest boundary's start (`Guard`), and the guard reads
//! only them and the units, so full and sparse execution decide alike. A deferral checks the accounts the boundaries
//! before it filled, so a boundary's point keeps room for that check, `TAIL_UNITS_PER_FILLED_ACCOUNT` units a filled
//! account: the point is kept only where the units so far leave that room below the horizon less its reserve, and the
//! guard is due that much earlier while it is the latest. A unit at which the guard is due is the return: it restores
//! the point and runs the deferral or the refusal, and the drains and the halt after it fit the reserve and the
//! point's room. Each restore point's root is the state root before the unit that sets the point. A whole engine
//! computes that root. A step from a witness cannot compute it, so the step uses the root of the claim it starts from
//! (`Standing`). When `apply` counts a command, its restore points hold no root.
//!
//! `Engine::apply` counts no unit. A bound from the engine's full state (`bound`) says when a command could take a
//! sixteenth of the horizon, or reach the guard's floor where that is lower (`Engine::counts`), and only then is the
//! command counted (`count`): in place, unit by unit, where the bound keeps the guard from falling due whichever
//! accounts fills touch, else first on a copy of the engine, then run with the verdict the count gives. Either way
//! the units are the ones `Engine::step` takes, so the bound decides what `apply` spends, never what it does.
//! `Engine::step` keeps the engine's state at a restore point only where the bound says the room could run out,
//! and `catch_up_pending` asks for `Tick`s first only where it says a deferral could fall, so the bound must never
//! fall below the actual count, which the tests hold it to.
//!
//! A step from a witness stores no state at a restore point, because its engine ends with the unit. A unit that returns
//! to a restore point runs instead on a witness of the state at that point (`Standing::at_point`). A side builds that
//! witness from the engine at the point. `Engine::return_state` gives that engine from the state stored there where the
//! bound said the room could run out. The witness's state is checked against the point's root. The accounts a fill had
//! touched there are checked against the point's touched-accounts root. An engine rebuilt from the root alone has no
//! stored state either. `Engine::witness_restore` gives such an engine the state at the point and the accounts a fill
//! had touched there. It checks each against the point's roots before the engine runs the returning unit.
//!
//! From `V120` a command's unit count is observable at the horizon: a command whose units reach it is deferred or
//! refused, where one whose units stop short of it applies. So a change that only splits a command's work into more
//! units ships without a protocol version only when no log at the release horizon, `TRACE_HORIZON`, can reach the
//! difference. The custody, governance and carry commands' walks, one receipt, move, election or entry a unit, are
//! such a change: a command applies differently under them only within their extra units of the horizon, which no
//! log can reach. The development-only `short-horizon` build, whose horizon is 2^8 units and which a production build
//! refuses, does reach it: a frontier advance over about 240 receipts there is refused where it applied before them.

mod bound;
mod continuation;
mod count;

pub(crate) use count::Foresight;

use std::collections::BTreeSet;

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use crate::closeout::{FilledRoot, FilledSet};
use crate::corporate::TimelineStage;
use crate::derived::DerivedOutput;
use crate::engine::Engine;
use crate::event::Event;
use crate::machine::stream::Stream;
use crate::machine::work::Task;
use crate::machine::{CommandInput, Continuation, EntryDigest, Phase, Program, StepError, UnitReport};
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, Millis};

/// The most units a command's trace may take, `M_max`: 2^32, eight 16-way levels of a dispute's dissection. A
/// `short-horizon` build, for development stacks only, takes 2^8.
pub const TRACE_HORIZON: u64 = if cfg!(feature = "short-horizon") { 1 << 8 } else { 1 << 32 };
/// The units kept back for a command's end, `R`: 2^12, for the return, the refusal's event and its drains, and the
/// halt, the input having been read before the guard opens. A `short-horizon` build keeps 2^4.
pub const TRACE_RESERVE: u64 = if cfg!(feature = "short-horizon") { 1 << 4 } else { 1 << 12 };
/// The units a deferral's check of one account a fill touched may take: its close-out of at most 256 positions, a
/// step each, and of its bets, with the drains of their events. A normal build allows 4,096 units for each account,
/// and a `short-horizon` build allows 4.
pub const TAIL_UNITS_PER_FILLED_ACCOUNT: u64 = if cfg!(feature = "short-horizon") { 4 } else { 4_096 };

/// The horizon an engine runs to: the release's, or one a test sets (`Engine::set_horizon`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Horizon {
    /// The most units a command's trace may take.
    pub units: u64,
    /// The units kept back for a command's end.
    pub reserve: u64,
}

/// What the continuation holds for the horizon guard, from the command's first phase under `V120`.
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

/// A restore point: the state root there, and the continuation's digest, stream, place and filled accounts, by their
/// tree's root and count. No check is under way at one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Restore {
    pub(crate) root: B256,
    pub(crate) digest: EntryDigest,
    #[serde(default)]
    pub(crate) stream: Stream,
    pub(crate) program: Program,
    #[serde(default, skip_serializing_if = "FilledRoot::is_empty")]
    pub(crate) filled_accounts: FilledRoot,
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

/// What a unit did, or for `apply`'s count, where it stopped.
pub(crate) enum Unit {
    /// The unit ran, moving the continuation on.
    Ran(UnitReport),
    /// The guard is due here: the count stops, with the verdict the return would take.
    Due(Verdict),
}

/// The engine's state at the restore points `Engine::step` may return to, encoded, where the bound kept it, and at the
/// boundary's the accounts a fill touched there, where the engine holds them all. INIT's are none.
#[derive(Debug, Default)]
pub(crate) struct RestoreStates {
    pub(crate) init: Option<Vec<u8>>,
    pub(crate) boundary: Option<Vec<u8>>,
    pub(crate) boundary_filled: Option<BTreeSet<AccountId>>,
}

/// How a unit runs: proving, as `Engine::step` does, or counting, as `apply`'s count does, with no root at a restore
/// point, no state kept there and no reads recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Prove,
    Count,
}

/// What a proving unit knows of the state it runs on besides the engine: the root before it, where the engine's state
/// is a witness's and cannot give it, and whether the engine already stands at the restore point the unit returns to,
/// as a witness of that point's state does.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Standing {
    pub(crate) root: Option<B256>,
    pub(crate) at_point: bool,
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

    /// A sixteenth of the horizon: the units past which the node warns, and the bound from which `apply` counts unless
    /// the guard can be due sooner (`Engine::counts`).
    pub const fn near(self) -> u64 {
        self.units >> 4
    }
}

impl Restore {
    /// The restore point `continuation` stands at, with `root` the state's root there.
    fn at(continuation: &Continuation, root: B256) -> Self {
        let filled = continuation.filled_accounts.noted;
        Self {
            root,
            digest: continuation.digest.clone(),
            stream: continuation.stream.clone(),
            program: continuation.program.clone(),
            filled_accounts: filled,
            tail: filled.count.saturating_mul(TAIL_UNITS_PER_FILLED_ACCOUNT),
        }
    }

    /// The boundaries the timeline had begun at this point.
    pub(crate) fn started(&self) -> u64 {
        match self.program.work.tasks.first() {
            Some(Task::Timeline(timeline)) => timeline.started,
            _ => 0,
        }
    }

    /// Whether a unit may resume from this point: one frame at `phase`, nothing pending in the stream, no walk under
    /// way but at a boundary's start the timeline alone, stopped before a boundary past its first with no deferral
    /// named yet, and room kept for each account a fill touched.
    pub(crate) fn well_formed(&self, phase: Phase) -> bool {
        let [frame] = self.program.frames.as_slice() else { return false };
        // No walk is under way at INIT, which comes before `Begin`'s first unit acts, nor at a boundary's start, which
        // comes after the waiting elections and the period's, notes' and epochs' closes, and before the dispatch's
        // walks and every walk after them.
        let walks_clear = self.program.locals.walks_clear();
        let work_fits = match (phase, self.program.work.tasks.as_slice()) {
            (Phase::Begin, []) => self.filled_accounts.is_empty(),
            (Phase::Timeline, [Task::Timeline(timeline)]) => {
                matches!(timeline.stage, TimelineStage::Next { .. })
                    && (1..u64::MAX / 2).contains(&timeline.started)
                    && timeline.first.is_some()
                    && timeline.defer_at.is_none()
            }
            _ => false,
        };
        walks_clear
            && work_fits
            && frame.phase == phase
            && frame.cursor.is_none()
            && frame.left == 0
            && self.stream.pending.is_empty()
            && self.filled_accounts.well_formed()
            && self.tail == self.filled_accounts.count.saturating_mul(TAIL_UNITS_PER_FILLED_ACCOUNT)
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

    /// The units the last command `apply` ran took, when it counted them: from `V120`, when the bound said they could
    /// reach a sixteenth of the horizon or the guard's floor (`Engine::counts`). For a command that returned to a
    /// restore point, the units it reached.
    pub fn trace_units(&self) -> Option<u64> {
        self.trace_units
    }

    /// The refusal of the command at `seq` from its INIT state: the command's seq taken and nothing else changed.
    pub(crate) fn refuse_trace(&mut self, seq: u64, boundary: Option<Millis>) -> Event {
        self.derived = DerivedOutput::default();
        self.fill_times.clear();
        self.last_seq = Some(seq);
        Event::TraceHorizonRefused { horizon: self.horizon.units, boundary }
    }

    /// From `V120`, at a command's first phase, opens the guard at INIT, at the root before the unit. A whole engine,
    /// given no `root`, keeps the state there where the bound says the room could run out.
    pub(crate) fn open_guard(
        &mut self,
        continuation: &mut Continuation,
        mode: Mode,
        input: &CommandInput,
        root: Option<B256>,
    ) {
        if self.protocol_version < ProtocolVersion::V120 {
            return;
        }
        // A step from a witness saves no restore state, though the continuation still records the restore point. The
        // step also counts no trace limit (`trace_bound`). That count reads every market and account, and a witness
        // gives only some of them.
        let whole = root.is_none();
        let root = self.restore_root(mode, root);
        continuation.guard = Some(Guard { init: Restore::at(continuation, root), boundary: None, fired: false });
        let room = !whole || self.untracked(|engine| engine.trace_bound(input.sequenced())) < self.horizon.guard_at();
        self.restore_states = RestoreStates::default();
        if mode == Mode::Prove && !room {
            self.restore_states.init = Some(self.encode_state());
        }
    }

    /// At the start of a catch-up boundary past the first, moves the guard's boundary restore point here, at the root
    /// before the unit, where the units so far leave the room a deferral from here keeps below the horizon less its
    /// reserve. A whole engine, given no `root`, keeps the state there where the bound from here says the room could
    /// run out.
    pub(crate) fn keep_boundary(
        &mut self,
        continuation: &mut Continuation,
        mode: Mode,
        input: &CommandInput,
        root: Option<B256>,
    ) {
        if !continuation.keep_point(self.horizon, || self.restore_root(mode, root)) || root.is_some() {
            // A step from a witness saves no restore state and counts no trace limit (`open_guard`).
            return;
        }
        let tail = continuation.filled_accounts.noted.count.saturating_mul(TAIL_UNITS_PER_FILLED_ACCOUNT);
        // While this point is the latest, the guard is due at the horizon less its reserve, less the point's room.
        let bound = continuation.units.saturating_add(self.untracked(|engine| engine.trace_bound(input.sequenced())));
        let due_at = self.horizon.guard_at().saturating_sub(tail);
        let kept = (mode == Mode::Prove && bound >= due_at).then(|| self.encode_state());
        let filled = kept.as_ref().and_then(|_| self.filled_accounts.noted.whole().cloned());
        self.restore_states.boundary = kept;
        self.restore_states.boundary_filled = filled;
    }

    /// Keeps `state`, this engine's encoding at the restore point the next unit of `continuation` returns to, with
    /// `filled`, the accounts a fill had touched there, for a step resumed on an engine rebuilt from the root alone,
    /// which keeps neither: the witness of the root and of the touched accounts' tree the continuation holds for the
    /// point.
    /// Error cases:
    /// - the next return takes up no restore point
    /// - `state` is not an engine's encoding whose root is the point's, or `filled` not the accounts its tree commits
    pub fn witness_restore(
        &mut self,
        continuation: &Continuation,
        state: &[u8],
        filled: &BTreeSet<AccountId>,
    ) -> Result<(), StepError> {
        // At a boundary's start the next unit first keeps its point here where there is room, and returns in place.
        if continuation.at_boundary_start() && continuation.point_fits_here(self.horizon) {
            return Err(StepError::NoRestorePoint);
        }
        let (point, slot) = continuation.return_point().ok_or(StepError::NoRestorePoint)?;
        let mut witness: Engine = serde_json::from_slice(state).map_err(|_| StepError::WitnessMismatch)?;
        let touched = FilledSet::of(filled.clone()).root();
        if B256::from(witness.state_root()) != point.root || touched != point.filled_accounts {
            return Err(StepError::WitnessMismatch);
        }
        let kept = Some(state.to_vec());
        match slot {
            Slot::Init => self.restore_states.init = kept,
            Slot::Boundary => {
                (self.restore_states.boundary, self.restore_states.boundary_filled) = (kept, Some(filled.clone()));
            }
        }
        Ok(())
    }

    /// The engine at the restore point the next unit of `continuation` returns to, with its root, from the state the
    /// bound kept there and the accounts a fill had touched there: what a side builds that unit's witness from. `None`
    /// when the unit takes up no point, or the bound kept no state there.
    #[doc(hidden)]
    pub fn return_state(&self, continuation: &Continuation) -> Option<Engine> {
        if continuation.at_boundary_start() && continuation.point_fits_here(self.horizon) {
            return None;
        }
        let (_, slot) = continuation.return_point()?;
        let (state, filled) = match slot {
            Slot::Init => (self.restore_states.init.as_ref(), None),
            Slot::Boundary => (self.restore_states.boundary.as_ref(), self.restore_states.boundary_filled.as_ref()),
        };
        let mut engine = Engine { horizon: self.horizon, ..Engine::default() };
        engine.restore_state(state?, continuation.ts);
        engine.filled_accounts.noted = FilledSet::of(filled.cloned().unwrap_or_default());
        engine.filled_accounts.roots();
        engine.state_root();
        Some(engine)
    }

    /// The unit that returns to a restore point: it restores the point the verdict names, unless the engine already
    /// stands there (`at_point`), then refuses the command, or names the boundary the timeline's next unit defers it
    /// at, after which the command only drains and halts. Returns how many events the command had released at the
    /// point it returned to, and the refusal.
    /// Error cases:
    /// - the bound kept no state at the point, none was witnessed, and the engine does not stand there
    pub(crate) fn return_to_restore_point(
        &mut self,
        continuation: &mut Continuation,
        input: &CommandInput,
        at_point: bool,
    ) -> Result<(Option<u64>, Option<Event>), StepError> {
        let (verdict, _) = continuation.verdict();
        let point = continuation.return_point().map(|(point, slot)| (point.clone(), slot));
        let restored = match point {
            Some((point, slot)) => {
                let (kept, filled) = match slot {
                    Slot::Init => (self.restore_states.init.take(), None),
                    Slot::Boundary => (self.restore_states.boundary.take(), self.restore_states.boundary_filled.take()),
                };
                if !at_point {
                    let state = kept.ok_or(StepError::Unrestorable)?;
                    self.restore_state(&state, continuation.ts);
                    // The accounts a fill touched there, kept or witnessed with the state; none at INIT.
                    self.filled_accounts.noted = FilledSet::of(filled.unwrap_or_default());
                    // The rest of the unit reads the state at the point, which the continuation's root for it commits.
                    self.start_reads();
                }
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
                continuation.defer_timeline_at(boundary);
                None
            }
        };
        Ok((restored, refusal))
    }

    /// The root a restore point holds: when proving, the state's, as the step knows it or else computes it; none when
    /// counting. Reading it is no read of the unit's.
    fn restore_root(&mut self, mode: Mode, root: Option<B256>) -> B256 {
        match mode {
            Mode::Prove => root.unwrap_or_else(|| B256::from(self.untracked(|engine| engine.state_root()))),
            Mode::Count => B256::ZERO,
        }
    }

    /// Returns this engine's encoding, which holds every part the root commits. Encoding it records no read of a
    /// tracked collection or of a part with a leaf of its own. Only a whole engine keeps its state. A step from a
    /// witness keeps none, since its engine ends with the unit, and a unit that returns stands on the state that the
    /// witness gives (`Standing::at_point`).
    fn encode_state(&mut self) -> Vec<u8> {
        // Every field is a map, list, string or integer.
        self.unnoted(|engine| engine.untracked(|engine| serde_json::to_vec(engine).expect("the engine encodes")))
    }

    /// Stands this engine at the state `state` encodes, at the same horizon, rebuilding what a decoded engine lacks at
    /// the command's stamp `ts`.
    fn restore_state(&mut self, state: &[u8], ts: Millis) {
        let horizon = self.horizon;
        // The state is this engine's own encoding, kept at a restore point.
        *self = serde_json::from_slice(state).expect("a kept state decodes");
        self.horizon = horizon;
        self.command_ms = ts;
        self.rebuild_resting();
        self.restore_indexes();
    }
}

#[cfg(test)]
mod tests;
