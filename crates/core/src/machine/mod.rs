//! `engine-core`'s commands as resumable micro-steps. `Engine::apply` runs a command as a fixed sequence of phases
//! (`program`), each one unit but a walk, which takes one member a unit: an account of the emission close's passes,
//! a market of the stress refresh, a withdrawal approval or a note payment. The live path runs every unit of a
//! command in one call and keeps nothing between them but the phase and `apply`'s locals.
//!
//! `Engine::step` runs one unit from a committed machine state: the state the root commits and a `Continuation`,
//! which holds everything else a later unit reads, under the latest version's root (`classes`). A command starts at INIT(seq, ts, I) and reads its input in
//! 64 KiB chunks, which I commits (`input`); its events stream into the entry's digest at most 64 KiB a unit
//! (`stream`, `digest`); HALT finalises the digest, which is the command's identity in the log's command prefix, and
//! a step from HALT is the identity. `Engine::claim_at` gives the (root, continuation hash) a dispute posts.

mod classes;
mod digest;
mod driver;
mod horizon;
mod input;
mod program;
mod reads;
mod stream;
pub use classes::{TransientClass, classify_transients};
pub use digest::{ENTRY_CHUNK, EntryDigest};
pub(crate) use horizon::{Guard, Mode, RestoreStates};
pub use horizon::{Horizon, TRACE_HORIZON, TRACE_RESERVE};
pub use input::{CommandInput, INPUT_CHUNK, InputCommitment, verify_chunk};
pub(crate) use program::is_admin;
pub use reads::{Read, ReadMode, UnitReads};
pub use stream::EVENT_BYTES_PER_UNIT;

use std::collections::BTreeSet;

use alloy_primitives::{B256, keccak256};
use serde::{Deserialize, Serialize};

use crate::command::Sequenced;
use crate::corporate::TimelineWalk;
use crate::emissions::EmissionClose;
use crate::engine::SequenceError;
use crate::event::{Event, Events};
use crate::machine::stream::{Segment, Stream};
use crate::notes::MAX_PAYMENTS_PER_COMMAND;
use crate::stress::StressRefresh;
use crate::types::{AccountId, MarketId, Millis};
use crate::withdrawal::MAX_WITHDRAWAL_APPROVALS_PER_COMMAND;

/// The phases of a command, in the order they run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Input,
    Begin,
    EmissionWeigh,
    EmissionAllocate,
    EmissionClose,
    NotesSettle,
    StakingClose,
    TurnTaken,
    Early,
    Timeline,
    Prices,
    CorporateTail,
    Rollovers,
    Dispatch,
    LateRollovers,
    FilledCheck,
    StressBegin,
    StressMarkets,
    StressEnd,
    Markouts,
    Withdrawals,
    NoteTerms,
    NotePayments,
    Binaries,
    Finish,
}

impl Phase {
    /// Every phase, in the order they run, each at its own discriminant.
    const ORDER: [Phase; 25] = [
        Phase::Input,
        Phase::Begin,
        Phase::EmissionWeigh,
        Phase::EmissionAllocate,
        Phase::EmissionClose,
        Phase::NotesSettle,
        Phase::StakingClose,
        Phase::TurnTaken,
        Phase::Early,
        Phase::Timeline,
        Phase::Prices,
        Phase::CorporateTail,
        Phase::Rollovers,
        Phase::Dispatch,
        Phase::LateRollovers,
        Phase::FilledCheck,
        Phase::StressBegin,
        Phase::StressMarkets,
        Phase::StressEnd,
        Phase::Markouts,
        Phase::Withdrawals,
        Phase::NoteTerms,
        Phase::NotePayments,
        Phase::Binaries,
        Phase::Finish,
    ];

    /// The phase after this one; none after `Finish`.
    fn next(self) -> Option<Phase> {
        Phase::ORDER.get(self as usize + 1).copied()
    }
}

/// Where a walk is: the last member it took.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cursor {
    Account(AccountId),
    Market(MarketId),
    /// A count of members taken, or a position in a list the continuation holds.
    Index(u64),
}

impl Cursor {
    /// The position a list walk has reached.
    fn index(self) -> usize {
        let Cursor::Index(at) = self else { panic!("a list walk's cursor is an index") };
        usize::try_from(at).expect("a position in a list held in memory")
    }

    /// The market a market walk last took.
    fn market(self) -> MarketId {
        let Cursor::Market(market) = self else { panic!("a market walk's cursor is a market") };
        market
    }
}

/// One frame of the command's place: its phase, the walk's cursor and the members the walk knows are left.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Frame {
    pub phase: Phase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub left: u64,
}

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
    /// The emission close under way: the weights, their total and what is allocated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) emission: Option<EmissionClose>,
    /// The stress refresh under way: its NAV and the admin outcome it re-appends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) stress: Option<StressRefresh>,
    /// From `V23`, the corporate timeline's place once it has started a boundary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) timeline: Option<TimelineWalk>,
    /// From `V115`, the catch-up boundary the horizon guard defers the command at, counted from one (`horizon`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) defer_at: Option<u64>,
}

/// Where a command is in its phases, and `apply`'s locals.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Program {
    pub(crate) frames: Vec<Frame>,
    #[serde(default)]
    pub(crate) locals: Locals,
}

impl Program {
    /// A program at `phase`.
    fn at(phase: Phase) -> Self {
        Self { frames: vec![Frame { phase, cursor: None, left: 0 }], locals: Locals::default() }
    }

    /// The phase the command is at.
    pub(crate) fn phase(&self) -> Phase {
        self.frames[0].phase
    }

    /// The innermost frame.
    pub(crate) fn frame(&self) -> &Frame {
        self.frames.last().expect("a program has its phase's frame")
    }

    /// The innermost frame, to move its walk on.
    pub(crate) fn frame_mut(&mut self) -> &mut Frame {
        self.frames.last_mut().expect("a program has its phase's frame")
    }

    /// Moves to the next phase.
    fn advance(&mut self) {
        let next = self.phase().next().expect("nothing follows the halt");
        self.enter(next);
    }

    /// Moves to the halt, past the phases left.
    fn finish(&mut self) {
        self.enter(Phase::Finish);
    }

    /// Makes `phase` the command's place, its walk not yet begun, reusing the frame's storage.
    fn enter(&mut self, phase: Phase) {
        self.frames.truncate(1);
        self.frames[0] = Frame { phase, cursor: None, left: 0 };
    }
}

/// How a phase's unit left it.
pub(crate) enum Flow {
    /// The phase is done; the next one runs.
    Next,
    /// A walk took a member and has more: it runs again.
    More,
    /// The command ends here; the phases left do not run.
    Done,
}

/// A command's phases as they run: the command, its place and locals, the events and whether a walk yields.
pub(crate) struct Run<'a> {
    pub(crate) cmd: &'a Sequenced,
    pub(crate) program: &'a mut Program,
    pub(crate) events: Events,
    /// Whether a walk takes one member a unit (a micro-step) or runs to its end (the live path).
    pub(crate) stepping: bool,
}

/// A micro-stepped command's state between units, beside the state the root commits.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Continuation {
    pub(crate) seq: u64,
    pub(crate) ts: Millis,
    /// I, and how many of its chunks the command has read.
    pub(crate) input: InputCommitment,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) read: u64,
    pub(crate) digest: EntryDigest,
    #[serde(default)]
    pub(crate) stream: Stream,
    pub(crate) program: Program,
    /// The accounts a fill touched, which the command checks once its fills are done.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) filled_accounts: BTreeSet<AccountId>,
    /// The units taken, the same in full and sparse execution.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) units: u64,
    /// HALT's d: the entry's digest, once the command has halted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) halted: Option<B256>,
    /// From `V115`, the horizon guard's restore points, from the command's first phase (`horizon`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) guard: Option<Guard>,
}

impl Continuation {
    /// INIT(seq, ts, I): a command at its first unit, hashing its entry in chunks when its seal is v2's.
    pub fn init(seq: u64, ts: Millis, input: InputCommitment, chunked: bool) -> Self {
        Self {
            seq,
            ts,
            input,
            read: 0,
            digest: EntryDigest::new(chunked),
            stream: Stream::default(),
            program: Program::at(Phase::Input),
            filled_accounts: BTreeSet::new(),
            units: 0,
            halted: None,
            guard: None,
        }
    }

    /// The canonical encoding a claim hashes.
    pub fn encode(&self) -> Vec<u8> {
        // Every field is a map, list, string or integer.
        serde_json::to_vec(self).expect("a continuation encodes")
    }

    /// A continuation from its encoding.
    /// Error cases:
    /// - bytes that are not a continuation's encoding
    pub fn decode(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }

    /// The keccak hash of the encoding: the continuation half of a claim.
    pub fn hash(&self) -> B256 {
        keccak256(self.encode())
    }

    /// HALT's d, once the command has halted.
    pub fn halted(&self) -> Option<B256> {
        self.halted
    }

    /// The units taken.
    pub fn units(&self) -> u64 {
        self.units
    }

    /// The command's place, innermost frame last.
    pub fn frames(&self) -> &[Frame] {
        &self.program.frames
    }

    /// Whether a unit can resume from this continuation over `input`: one frame, the halt only at `Finish`, the
    /// input read within its chunks, each pending input segment within the input, each walk's cursor of its phase's
    /// kind and within what it walks, an emission close within its budget, an admin command's last event held back
    /// exactly from its first phase to the stress refresh, no fills noted before the command begins, and every count
    /// far from overflow.
    fn well_formed(&self, input: &CommandInput) -> bool {
        let [frame] = self.program.frames.as_slice() else { return false };
        let bounded = |at: u64, bound: usize| at.checked_add(frame.left) == Some(bound as u64);
        let cursor_fits = match (frame.phase, frame.cursor) {
            (_, None) => true,
            (Phase::EmissionWeigh, Some(Cursor::Account(_))) => true,
            (Phase::StressMarkets, Some(Cursor::Market(_))) => frame.left > 0,
            (Phase::EmissionAllocate, Some(Cursor::Index(at))) => {
                self.program.locals.emission.as_ref().is_some_and(|close| at <= close.weights.len() as u64)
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
        // The allocation takes the weight at its cursor next, a position `cursor_fits` holds within the weights.
        let next = (frame.phase == Phase::EmissionAllocate)
            .then(|| frame.cursor.map_or(0, |cursor| if let Cursor::Index(at) = cursor { at as usize } else { 0 }));
        let emission_fits = self.program.locals.emission.as_ref().is_none_or(|close| close.allocatable(next));
        // An admin command holds its last event back from its first phase until the stress refresh takes it.
        let earlier = &self.stream.earlier;
        let held_back =
            is_admin(&input.sequenced().cmd) && Phase::Begin < frame.phase && frame.phase <= Phase::StressBegin;
        let hold_fits = earlier.hold_back == held_back && (earlier.held.is_none() || earlier.hold_back);
        let fills_fit = self.filled_accounts.is_empty() || frame.phase > Phase::Begin;
        // Every count a unit moves on stays far from overflow, and the open chunk within its 64 KiB.
        let digest_fits =
            |digest: &EntryDigest| digest.len < u64::MAX / 2 && digest.in_chunk <= (ENTRY_CHUNK as u64).min(digest.len);
        let counts_fit =
            [self.units, self.stream.events].iter().all(|count| *count < u64::MAX / 2) && digest_fits(&self.digest);
        // The timeline's place from its first boundary on, and a deferral only where the guard names one.
        let walk = self.program.locals.timeline.as_ref();
        let started = walk.map_or(0, |walk| walk.started);
        let walk_fits = walk.is_none_or(|walk| {
            frame.phase >= Phase::Timeline
                && walk.started >= 1
                && walk.started < u64::MAX / 2
                && walk.walked <= walk.started
                && walk.first.is_some()
                && (!walk.between || frame.phase == Phase::Timeline)
        });
        let guard = self.guard.as_ref();
        let fired = guard.is_some_and(|guard| guard.fired);
        let defer_fits = self.program.locals.defer_at.is_none_or(|at| {
            (frame.phase == Phase::Timeline && fired && started.checked_add(1) == Some(at))
                || frame.phase == Phase::Finish
        });
        let guard_fits = guard.is_none_or(|guard| {
            // The latest boundary's point is the start of a boundary the timeline has reached, until it fires.
            let boundary_fits = guard.boundary.as_ref().is_none_or(|point| {
                point.well_formed(Phase::Timeline)
                    && digest_fits(&point.digest)
                    && point.program.locals.emission.is_none()
                    && point.program.locals.stress.is_none()
                    && (guard.fired || point.started() <= started)
            });
            frame.phase > Phase::Begin
                && guard.init.well_formed(Phase::Begin)
                && digest_fits(&guard.init.digest)
                && boundary_fits
                && (!guard.fired || frame.phase == Phase::Finish || (frame.phase == Phase::Timeline && defer_fits))
        });
        cursor_fits
            && segments_fit
            && read_fits
            && emission_fits
            && counts_fit
            && hold_fits
            && fills_fit
            && walk_fits
            && defer_fits
            && guard_fits
            && (self.halted.is_none() || frame.phase == Phase::Finish)
    }
}

/// What a unit did, or for `apply`'s count, where it stopped.
pub(crate) enum Unit {
    /// The unit ran, leaving the continuation after it.
    Ran(Continuation, UnitReport),
    /// The guard is due here: the count stops, with the verdict the return would take.
    Due(Continuation, horizon::Verdict),
}

/// What a dispute posts at a step: the state root and the continuation's hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub root: B256,
    pub continuation: B256,
}

/// What one unit did.
#[derive(Clone, Debug, PartialEq)]
pub struct UnitReport {
    /// The phase the unit ran in, `Input` and `Finish` for the driver's own units, or for a drain unit the phase that
    /// runs after it.
    pub phase: Phase,
    /// Whether the unit only put pending event bytes into the digest.
    pub drain: bool,
    /// The events the unit released to the stream, in order.
    pub events: Vec<Event>,
    /// The state the unit read.
    pub reads: UnitReads,
    /// For the unit that returned to a horizon restore point, the events the command had released there: those
    /// released after them are undone, and the command's events are the first this many and those from this unit on.
    pub restored: Option<u64>,
}

/// Why a step was refused.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum StepError {
    #[error("the input does not match the continuation's I, seq or stamp")]
    InputMismatch,
    #[error("the continuation names a place no unit resumes from")]
    Malformed,
    #[error("the unit returns to a horizon restore point at which no state was kept")]
    Unrestorable,
    #[error("the next unit returns to no horizon restore point")]
    NoRestorePoint,
    #[error("the state given for a horizon restore point is not the one its root commits")]
    WitnessMismatch,
    #[error(transparent)]
    Sequence(#[from] SequenceError),
}

/// Whether `n` is zero, for serde.
pub(crate) fn is_zero(n: &u64) -> bool {
    *n == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_phase_sits_at_its_discriminant_and_the_halt_is_last() {
        Phase::ORDER.iter().enumerate().for_each(|(at, phase)| assert_eq!(*phase as usize, at));
        assert_eq!(Phase::Binaries.next(), Some(Phase::Finish));
        assert_eq!(Phase::Finish.next(), None);
    }
}
