//! `engine-core`'s commands as resumable micro-steps. `Engine::apply` runs a command as a fixed sequence of phases
//! (`program`), each one unit but a walk, which takes one member a unit: an account of the emission close's passes,
//! a market of the stress refresh, a withdrawal approval, a note payment, a holding of the notes' accrual, an account,
//! award or staker of a staking epoch close, an award an approval compares, a holder, debtor's bet or strike of the
//! binary settlement, and a holder of a snapshot `V118`'s activation splits. A phase's price walks, fills, close-outs,
//! orders and admin commands' walks are tasks on a stack instead, each taking one member a unit (`work`). The live path
//! runs every unit of a command in one call and keeps nothing between them but the phase, `apply`'s locals, which hold
//! the walks under way, and the stack.
//!
//! `Engine::step` runs one unit from a committed machine state: the state the root commits and a `Continuation`,
//! which holds everything else a later unit reads, under the latest version's root (`classes`). A command starts at INIT(seq, ts, I) and reads its input in
//! 64 KiB chunks, which I commits (`input`); its events stream into the entry's digest at most 64 KiB a unit
//! (`stream`, `digest`); HALT finalises the digest, which is the command's identity in the log's command prefix, and
//! a step from HALT is the identity. `Engine::claim_at` gives the (root, continuation hash) a dispute posts.

mod classes;
mod digest;
mod driver;
mod early;
mod input;
mod program;
mod reads;
mod stream;
mod walks;
mod timeline;
pub(crate) mod work;
pub use crate::admin::activation::MigrationStep;
pub use classes::{TransientClass, classify_transients};
pub use digest::{ENTRY_CHUNK, EntryDigest};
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
use crate::emissions::EmissionClose;
use crate::engine::SequenceError;
use crate::event::{Event, Events};
use crate::governance::VotedWalk;
use crate::machine::stream::{Segment, Stream};
use crate::machine::work::Work;
use crate::notes::{MAX_PAYMENTS_PER_COMMAND, NotesSettle, TermsChange};
use crate::staking::StakingClose;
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
    /// kind and within what it walks, an emission close within its budget, each other walk under way only in its own
    /// phase, an admin command's last event held back exactly from its first phase to the stress refresh, no fills
    /// noted before the command begins, the phase's nested walks ones a unit resumes from (`work::Work::fits`), the
    /// first the walk its command sets off (`work::Work::runs_for`) and none while a passed change's own walk or an
    /// activation's migration is under way, a multi-order's events held only while its legs are under way, an
    /// activation's migration only where its command applies it (`Migration::fits`), and every count far from overflow.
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
        let walks_fit = self.program.locals.walks_fit(frame.phase, &input.sequenced().cmd);
        // The phase's walks are ones it starts, each waiting on the next, the last one a unit ends at; only a
        // multi-order's command runs its legs.
        let work = &self.program.work;
        // A passed change's own walk runs before its action sets off any.
        let work_fits = work.fits(frame.phase, earlier.group.is_some())
            && work.runs_for(frame.phase, &input.sequenced().cmd)
            && (self.program.locals.voted.is_none() || work.is_empty())
            && (self.migration.is_none() || work.is_empty());
        let staking_activation = self.program.locals.staking_activation;
        let migration_fits = (self.migration.as_ref())
            .is_none_or(|migration| migration.fits(frame.phase, input.sequenced(), staking_activation));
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
            && (self.halted.is_none() || frame.phase == Phase::Finish)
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
}

/// Why a step was refused.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum StepError {
    #[error("the input does not match the continuation's I, seq or stamp")]
    InputMismatch,
    #[error("the continuation names a place no unit resumes from")]
    Malformed,
    #[error(transparent)]
    Sequence(#[from] SequenceError),
}

/// Whether `n` is zero, for serde.
fn is_zero(n: &u64) -> bool {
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
