//! `engine-core`'s commands as resumable micro-steps. `Engine::apply` runs a command as a fixed sequence of phases
//! (`program`), each one unit but a walk, which takes one member a unit: an account of the emission close's passes,
//! a market of the stress refresh, a withdrawal approval, a note payment, a holding of the notes' accrual, an account,
//! award or staker of a staking epoch close, an award an approval compares, an account of the toxicity history's clamp
//! a `SetParams` makes, a holder, debtor's bet or strike of the binary settlement, and a holder of a snapshot `V118`'s
//! activation splits. A phase's price walks, fills, close-outs, orders and admin commands' walks are tasks on a stack
//! instead, each taking one member a unit (`work`). The live path runs every unit of a command in one call and keeps
//! nothing between them but the phase, `apply`'s locals, which hold the walks under way, and the stack.
//!
//! `Engine::step` runs one unit from a committed machine state: the state the root commits and a `Continuation`,
//! which holds everything else a later unit reads, under the latest version's root (`classes`). A command starts at INIT(seq, ts, I) and reads its input in
//! 64 KiB chunks, which I commits (`input`); its events stream into the entry's digest at most 64 KiB a unit
//! (`stream`, `digest`); HALT finalises the digest, which is the command's identity in the log's command prefix, and
//! a step from HALT is the identity. `Engine::claim_at` gives the (root, continuation hash) a dispute posts.

mod checks;
mod classes;
mod digest;
mod driver;
mod early;
mod horizon;
mod input;
mod program;
mod reads;
mod stream;
mod walks;
pub(crate) mod work;
pub use crate::admin::activation::MigrationStep;
pub use classes::{TransientClass, classify_transients};
pub use digest::{ENTRY_CHUNK, EntryDigest};
pub(crate) use horizon::{Guard, Mode, RestoreStates, Standing, Unit};
pub use horizon::{Horizon, TAIL_UNITS_PER_FILLED_ACCOUNT, TRACE_HORIZON, TRACE_RESERVE};
pub use input::{CommandInput, INPUT_CHUNK, InputCommitment, verify_chunk};
pub(crate) use program::is_admin;
pub use reads::{Read, ReadMode, UnitReads};
pub use stream::EVENT_BYTES_PER_UNIT;

use std::collections::BTreeSet;

use alloy_primitives::{B256, keccak256};
use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::admin::activation::Migration;
use crate::binary::BinarySettlement;
use crate::command::{Command, Sequenced};
use crate::corporate::TimelineWalk;
use crate::emissions::EmissionClose;
use crate::engine::SequenceError;
use crate::event::{Event, Events};
use crate::governance::VotedWalk;
use crate::machine::stream::Stream;
use crate::machine::work::Work;
use crate::notes::{NotesSettle, TermsChange};
use crate::staking::StakingClose;
use crate::stress::StressRefresh;
use crate::types::{AccountId, MarketId, Millis};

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
    ToxicityClamp,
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
    const ORDER: [Phase; 26] = [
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
        Phase::ToxicityClamp,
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
    /// Whether each walk under way is one of `phase`, `cmd`'s: the staking closes' in an activation's early phase too.
    fn walks_fit(&self, phase: Phase, cmd: &Command) -> bool {
        let activation_close = phase == Phase::Early && self.staking_activation;
        (self.notes.is_none() || phase == Phase::NotesSettle)
            && (self.staking.is_none() || phase == Phase::StakingClose || activation_close)
            && (self.voted.is_none() || (phase == Phase::Dispatch && matches!(cmd, Command::ApplyProposal(_))))
            && (self.note_terms.is_none() || phase == Phase::NoteTerms)
            && (self.binaries.is_none() || phase == Phase::Binaries)
    }
}

/// How a resumable walk's unit left it: with members left, or done with what it yields.
pub(crate) enum Progress<T> {
    More,
    Done(T),
}

/// Where a command is in its phases, `apply`'s locals, and the walks its phase nests.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Program {
    pub(crate) frames: Vec<Frame>,
    #[serde(default)]
    pub(crate) locals: Locals,
    #[serde(default, skip_serializing_if = "Work::is_empty")]
    pub(crate) work: Work,
}

impl Program {
    /// A program at `phase`.
    fn at(phase: Phase) -> Self {
        Self { frames: vec![Frame { phase, cursor: None, left: 0 }], locals: Locals::default(), work: Work::default() }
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
        // A phase ends only once its walks are done.
        assert!(self.work.is_empty(), "a phase ends with its walks");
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
    /// The activation under way, whose steps the phase it applies in runs (`admin::activation`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) migration: Option<Migration>,
    /// The units taken, the same in full and sparse execution.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) units: u64,
    /// HALT's d: the entry's digest, once the command has halted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) halted: Option<B256>,
    /// From `V120`, the horizon guard's restore points, from the command's first phase (`horizon`).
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
            migration: None,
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

/// Whether an amount a walk sums is far from overflow, as one summed from honest state is: adding any amount the state
/// holds cannot overflow it.
pub(crate) fn far_from_overflow(amount: Fixed) -> bool {
    amount.raw().unsigned_abs() <= (i128::MAX / 4).unsigned_abs()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Engine;

    #[test]
    fn each_phase_sits_at_its_discriminant_and_the_halt_is_last() {
        Phase::ORDER.iter().enumerate().for_each(|(at, phase)| assert_eq!(*phase as usize, at));
        assert_eq!(Phase::Binaries.next(), Some(Phase::Finish));
        assert_eq!(Phase::Finish.next(), None);
    }

    #[test]
    fn a_refused_step_leaves_the_clock_and_an_unindexed_engine_as_it_found_them() {
        let mut engine = Engine::new();
        let ts = 24 * 60 * 60 * 1000;
        let input = CommandInput::new(Sequenced { seq: 0, ts, cmd: Command::Tick }, None);
        let mut continuation = Continuation::init(0, ts, input.commitment(), true);
        continuation.units = u64::MAX - 1;
        let (clock, unindexed) = (engine.command_ms, engine.hot_indexes.is_none());
        let refused = engine.step(continuation, &input).map(|(_, report)| report);
        assert_eq!(refused, Err(StepError::Malformed));
        assert_eq!((engine.command_ms, engine.hot_indexes.is_none()), (clock, unindexed));
        assert!(unindexed, "a new engine builds its indexes at its first unit");
    }
}
