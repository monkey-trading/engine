//! The machine's drivers: `Engine::apply`, which runs every unit of a command in one call, `Engine::step`, which
//! runs one unit from a continuation, and `Engine::claim_at`.

use alloy_primitives::B256;

use crate::command::{AdminCommand, Command, Sequenced};
use crate::engine::{Engine, SequenceError};
use crate::event::{Event, Events};
use crate::machine::horizon::{Foresight, Standing, Verdict};
use crate::machine::work::Task;
use crate::machine::{
    Claim, CommandInput, Continuation, Cursor, EVENT_BYTES_PER_UNIT, Flow, Mode, Phase, Program, Read, ReadMode, Run,
    StepError, Unit, UnitReads, UnitReport,
};
use crate::protocol::ProtocolVersion;
use crate::types::MAX_STAMP_MS;

impl Engine {
    /// Applies one sequenced command and returns the events it produced, running every unit of its phases in one
    /// call. A refused command is an event, not an error; an error means the sequencer broke its own contract.
    /// Error cases:
    /// - `seq` is not exactly one more than the last applied (or 0 for the first)
    /// - `ts` is earlier than the last applied
    /// - `ts` is later than the end of 9999, the latest stamp the engine accepts
    pub fn apply(&mut self, sequenced: &Sequenced) -> Result<Vec<Event>, SequenceError> {
        self.check_sequence(sequenced)?;
        let mut program = Program::at(Phase::Begin);
        // From `V120` a command the bound says could reach the units `Engine::counts` names is counted: in place where
        // the guard cannot fall due, else first on a copy, then run as the count decides.
        match self.foresee(sequenced) {
            Foresight::InPlace => return Ok(self.apply_in_place(sequenced)),
            Foresight::Copied(Some(Verdict::Refuse { boundary })) => {
                return Ok(vec![self.refuse_trace(sequenced.seq, boundary)]);
            }
            Foresight::Copied(Some(Verdict::Defer { boundary })) => program.locals.defer_at = Some(boundary),
            Foresight::Copied(None) | Foresight::Uncounted => {}
        }
        let mut run = Run { cmd: sequenced, program: &mut program, events: Events::default(), stepping: false };
        loop {
            match self.run_phase(&mut run) {
                Flow::Next => run.program.advance(),
                Flow::More => continue,
                Flow::Done => break,
            }
            if run.program.phase() == Phase::Finish {
                break;
            }
        }
        assert!(self.migration.is_none(), "an activation's migration ends in its command");
        Ok(run.events.into_vec())
    }

    /// Runs one unit of the command `input` holds from `continuation`, this engine holding the state its claim's
    /// root commits, and returns the continuation after it with what the unit did. A unit first puts pending event
    /// bytes into the entry's digest; otherwise it reads an input chunk, runs a unit of the command's phase, or halts.
    /// Every unit but a halted command's moves the continuation on (`units` counts them), so only a step from HALT is
    /// the identity. From `V120` a unit at which the horizon guard is due returns to a restore point (`horizon`) and
    /// says so (`UnitReport::restored`); its reads are of the state at that point, whose root the continuation holds.
    /// The input is the one the continuation's I commits, so each chunk a unit reads is proven against it; a step
    /// given one chunk proves it with `verify_chunk`. The engine's derived indexes must be the ones its state gives,
    /// as `apply` needs them: after a decode, those `Engine::rebuild_resting` and `Engine::restore_indexes` rebuild.
    /// Error cases:
    /// - `input` is not the command the continuation's INIT names
    /// - the continuation names a place no unit resumes from, such as a chunk past the input's last
    /// - at its first phase, the command's seq or stamp is one `apply` refuses
    /// - the unit returns to a restore point at which the bound kept no state, and none was witnessed
    /// - the unit allocates a MONKEY period close's weight the engine does not hold: an engine decoded during the close
    ///   holds none, and a micro-step's holds only the one its witness gives
    /// - the unit runs a phase while the engine does not hold the accounts a fill touched as the continuation commits
    ///   them: an engine decoded after a fill holds none
    pub fn step(
        &mut self,
        continuation: Continuation,
        input: &CommandInput,
    ) -> Result<(Continuation, UnitReport), StepError> {
        self.step_at(continuation, input, Standing::default())
    }

    /// `step`, knowing of the state what `standing` says: for a witness's state, the root before the unit and whether
    /// it is already the state of the restore point the unit returns to.
    /// Error cases:
    /// - as `step`
    pub(crate) fn step_at(
        &mut self,
        mut continuation: Continuation,
        input: &CommandInput,
        standing: Standing,
    ) -> Result<(Continuation, UnitReport), StepError> {
        let sequenced = input.sequenced();
        if input.commitment() != continuation.input
            || (sequenced.seq, sequenced.ts) != (continuation.seq, continuation.ts)
        {
            return Err(StepError::InputMismatch);
        }
        // What deciding whether a unit can go on from the continuation reads is the unit's read too, so a witness built
        // from the unit's reads gives it. A decoded engine rebuilds its derived indexes, at the command's stamp, first;
        // a unit that runs no phase leaves the clock, and indexes it had none of, as it found them.
        let clock = std::mem::replace(&mut self.command_ms, continuation.ts);
        let unindexed = self.hot_indexes.is_none();
        self.ensure_hot_indexes();
        self.start_reads();
        // A step from HALT is the identity: it counts no unit.
        let identity = continuation.halted.is_some();
        let note_value = self.untracked(|engine| engine.note_value_inputs());
        let mut report = self.unit(&mut continuation, input, Mode::Prove, standing).map(|unit| match unit {
            Unit::Ran(report) => report,
            Unit::Due(_) => unreachable!("a proving unit takes the return itself"),
        });
        let mut reads = self.take_reads();
        // A unit that moves what a note's value reads while there are claims has the notes' market leaf marked at a
        // note's value, which reads every market, as the root after it is taken.
        let after = note_value.as_ref().and_then(|_| self.note_value_inputs());
        if after.as_ref().is_some_and(|after| after.reads_nav() && Some(after) != note_value.as_ref()) {
            let entries = self.markets.len() as u64;
            reads.reads.push(Read { collection: "markets", mode: ReadMode::Iteration, key: None, entries });
        }
        let ran = report
            .as_ref()
            .is_ok_and(|report| !identity && !report.drain && !matches!(report.phase, Phase::Input | Phase::Finish));
        if !ran {
            self.command_ms = clock;
            if unindexed {
                self.hot_indexes = None;
            }
        }
        if let Ok(report) = report.as_mut() {
            report.reads = reads;
        }
        let report = report?;
        if !identity {
            continuation.units += 1;
        }
        Ok((continuation, report))
    }

    /// `step`'s unit once its reads are being recorded, or for `apply`'s count a unit counted (`horizon::Mode`), which
    /// stops where the guard is due and hands back the verdict there: refused for a continuation no unit can go on
    /// from, the identity from HALT, else, from `V120`, the return to a restore point where the guard is due, its
    /// events' bytes put into the digest, an input chunk read, a unit of its phase or the halt. The report's reads
    /// are `step`'s to fill, and the caller counts the unit.
    pub(crate) fn unit(
        &mut self,
        continuation: &mut Continuation,
        input: &CommandInput,
        mode: Mode,
        standing: Standing,
    ) -> Result<Unit, StepError> {
        let sequenced = input.sequenced();
        // An engine standing at the restore point the unit returns to holds that point's state, which the walks under
        // way, all of which the return drops, need not belong to.
        if !continuation.well_formed(input) || !(standing.at_point || self.admits(continuation, &sequenced.cmd)) {
            return Err(StepError::Malformed);
        }
        let reads = UnitReads::default;
        if continuation.halted.is_some() {
            let report =
                UnitReport { phase: Phase::Finish, drain: false, events: Vec::new(), reads: reads(), restored: None };
            return Ok(Unit::Ran(report));
        }
        // At a catch-up boundary's start past the first, the guard's latest restore point moves here where there is
        // room, before the guard is read.
        if continuation.at_boundary_start() {
            self.keep_boundary(continuation, mode, input, standing.root);
        }
        if standing.at_point && !continuation.guard_due(self.horizon) {
            return Err(StepError::Malformed);
        }
        if continuation.guard_due(self.horizon) {
            if mode == Mode::Count {
                return Ok(Unit::Due(continuation.verdict().0));
            }
            let (restored, refusal) = self.return_to_restore_point(continuation, input, standing.at_point)?;
            let mut report = match refusal {
                Some(event) => {
                    continuation.stream.absorb(&mut continuation.digest, input.bytes(), EVENT_BYTES_PER_UNIT);
                    UnitReport {
                        phase: Phase::Finish,
                        drain: false,
                        events: vec![event],
                        reads: reads(),
                        restored: None,
                    }
                }
                None => {
                    self.check_filled(continuation, mode)?;
                    self.compute(continuation, input, mode)
                }
            };
            report.restored = restored;
            return Ok(Unit::Ran(report));
        }
        if !continuation.stream.pending.is_empty() {
            continuation.stream.absorb(&mut continuation.digest, input.bytes(), EVENT_BYTES_PER_UNIT);
            let phase = continuation.program.phase();
            let report = UnitReport { phase, drain: true, events: Vec::new(), reads: reads(), restored: None };
            return Ok(Unit::Ran(report));
        }
        Ok(Unit::Ran(match continuation.program.phase() {
            Phase::Input => read_chunk(continuation, input),
            Phase::Finish => {
                self.restore_states = Default::default();
                halt(continuation, input)
            }
            phase => {
                if phase == Phase::Begin && continuation.program.locals.elections.is_none() {
                    self.check_sequence(sequenced)?;
                    self.open_guard(continuation, mode, input, standing.root);
                } else if phase == Phase::Begin && (self.last_seq, self.now) != (Some(sequenced.seq), sequenced.ts) {
                    // A `Begin` taking waiting elections has had its first unit, which took the command's seq.
                    return Err(StepError::Malformed);
                }
                // A return, a drain or the halt reads no weight; a unit of a close's allocation reads one.
                if !self.holds_next_weight(continuation) {
                    return Err(StepError::Unweighed);
                }
                self.check_filled(continuation, mode)?;
                self.compute(continuation, input, mode)
            }
        }))
    }

    /// The claim a dispute posts at `step` of the command `input` holds, from this engine's state before it: the
    /// state root and the continuation's hash after `step` units, HALT's for a step past the command's last. Leaves
    /// the engine at that step and returns the continuation there.
    /// Error cases:
    /// - as `step`
    pub fn claim_at(
        &mut self,
        input: &CommandInput,
        chunked: bool,
        step: u64,
    ) -> Result<(Claim, Continuation), StepError> {
        let sequenced = input.sequenced();
        let mut continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), chunked);
        let mut taken = 0;
        while taken < step && continuation.halted.is_none() {
            continuation = self.step(continuation, input)?.0;
            taken += 1;
        }
        let claim = Claim { root: B256::from(self.state_root()), continuation: continuation.hash() };
        Ok((claim, continuation))
    }

    /// Whether the engine holds the weight a period close's allocation unit at `continuation` takes, where it takes
    /// one: the engine that weighed the period holds every weight, and a micro-step's the one its witness gives, while
    /// an engine decoded from its state holds none.
    fn holds_next_weight(&self, continuation: &Continuation) -> bool {
        let Some(close) = continuation.program.locals.emission.as_ref() else { return true };
        next_weight_at(continuation)
            .filter(|at| *at < close.weights.len())
            .is_none_or(|at| self.emission_weights.get(at).is_some())
    }

    /// Holds the unit to the accounts a fill touched that the engine holds: those `continuation` commits, as the engine
    /// that ran the command's units holds them or a micro-step's witness proved their parts; when counting, by their
    /// counts alone (`Filled::committed`).
    /// Error cases:
    /// - the engine holds other accounts, as one decoded after a fill does
    fn check_filled(&mut self, continuation: &Continuation, mode: Mode) -> Result<(), StepError> {
        if self.filled_accounts.committed(mode) != continuation.filled_accounts {
            return Err(StepError::Untouched);
        }
        Ok(())
    }

    /// Whether this engine's state is one `continuation`'s locals can belong to, for `cmd`: an activation under way only
    /// as `Engine::admits_migration` admits it; an emission close under way only of the engine's open period, at its
    /// budget, closing to the later period the command's stamp is in, with any weights the engine holds held with
    /// the close's accumulator and the weight its allocation takes next within the budget; each other walk under way
    /// one its next unit can take from here (`Engine::admits_notes_settle`, `admits_staking_close`,
    /// `admits_voted_walk`, `admits_terms_change`, `admits_binary_settlement`, `admits_due_elections`,
    /// `admits_frontier_advance`, `admits_reorganisation`, `admits_terms_refresh`, `admits_repayment` and
    /// `admits_carry_walk`); nested walks that name only what the state holds where they read it
    /// (`Engine::admits_work`); and a corporate timeline to the command's stamp.
    fn admits(&self, continuation: &Continuation, cmd: &Command) -> bool {
        if continuation.migration.as_ref().is_some_and(|migration| !self.admits_migration(migration)) {
            return false;
        }
        // A phase runs its nested walks only from the version it runs them at.
        let runs_walks = match continuation.program.phase() {
            Phase::Prices => self.protocol_version >= ProtocolVersion::V12,
            Phase::Timeline | Phase::CorporateTail => self.protocol_version >= ProtocolVersion::V23,
            _ => true,
        };
        let work = &continuation.program.work;
        if !(work.is_empty() || runs_walks) || !self.admits_work(work) {
            return false;
        }
        // The corporate timeline catches up to the command's own stamp.
        if let Some(Task::Timeline(timeline)) = work.tasks.first()
            && timeline.target != continuation.ts
        {
            return false;
        }
        let (locals, now) = (&continuation.program.locals, continuation.ts);
        // The weights the engine holds are the close's, as the engine weighed them or the witness proved one, and the
        // weight the allocation takes next, where the engine holds it (`Engine::holds_next_weight`), fits the budget.
        let next = next_weight_at(continuation).and_then(|at| self.emission_weights.get(at));
        let emission_fits = locals.emission.as_ref().is_none_or(|close| {
            self.emissions.as_ref().is_some_and(|emissions| {
                let schedule = emissions.schedule;
                emissions.period == close.open
                    && close.current > close.open
                    && schedule.period_at(now) == Some(close.current)
                    && close.budget.0 == schedule.budget(close.open)
            }) && self.emission_weights.held_with(&close.weights)
                && next.is_none_or(|&(_, weight)| close.allocatable(Some(weight)))
        });
        let voted_fits = locals.voted.as_ref().is_none_or(|walk| match cmd {
            Command::ApplyProposal(voted) => self.admits_voted_walk(voted, walk, now),
            _ => false,
        });
        let frontier_fits = locals.frontier.as_ref().is_none_or(|advance| match cmd {
            Command::CustodyFinalised(checkpoint) => self.admits_frontier_advance(advance, *checkpoint),
            _ => false,
        });
        let reorganisation_fits = locals.reorganisation.as_ref().is_none_or(|walk| match cmd {
            Command::CustodyReorganisation { moves } => self.admits_reorganisation(moves, walk),
            _ => false,
        });
        let carry_fits = locals.carry.as_ref().is_none_or(|walk| match cmd {
            Command::Admin(admin @ AdminCommand::CarryState(part)) => self.admits_carry_walk(admin, part, walk),
            _ => false,
        });
        let committed = self.custody_indexes.as_ref().is_some_and(|custody| custody.build.is_none());
        let terms_fit = locals.terms.as_ref().is_none_or(|refresh| self.admits_terms_refresh(refresh))
            && (!locals.terms_stale || (committed && locals.reorganisation.is_some()));
        let repayment_fits = locals.repayment.as_ref().is_none_or(|repayment| {
            self.repaying_receipt(cmd).is_some_and(|receipt| self.admits_repayment(repayment, &receipt))
        });
        // The first unit of a `Begin` taking waiting elections opened the horizon guard from `V120`, and the walk's
        // later units do not open it again: while the walk is under way the guard is on from that version and off
        // before it.
        let elections_fit = locals.elections.as_ref().is_none_or(|walk| {
            self.admits_due_elections(walk, now)
                && continuation.guard.is_some() == (self.protocol_version >= ProtocolVersion::V120)
        });
        emission_fits
            && elections_fit
            && voted_fits
            && frontier_fits
            && reorganisation_fits
            && terms_fit
            && repayment_fits
            && carry_fits
            && locals.notes.as_ref().is_none_or(|settle| self.admits_notes_settle(settle, now))
            && locals.staking.as_ref().is_none_or(|close| self.admits_staking_close(close, now))
            && locals.note_terms.as_ref().is_none_or(|change| self.admits_terms_change(change, now))
            && locals.binaries.as_ref().is_none_or(|settlement| self.admits_binary_settlement(settlement, now))
    }

    /// Whether `sequenced` may follow the last command applied.
    /// Error cases:
    /// - `seq` is not exactly one more than the last applied (or 0 for the first)
    /// - `ts` is earlier than the last applied
    /// - `ts` is later than the end of 9999, the latest stamp the engine accepts
    fn check_sequence(&self, sequenced: &Sequenced) -> Result<(), SequenceError> {
        let expected = self.last_seq.map_or(0, |n| n + 1);
        if sequenced.seq != expected {
            return Err(SequenceError::Gap { expected, got: sequenced.seq });
        }
        if sequenced.ts < self.now {
            return Err(SequenceError::TimeReversed { last: self.now, got: sequenced.ts });
        }
        if sequenced.ts > MAX_STAMP_MS {
            return Err(SequenceError::StampOutOfRange { seq: sequenced.seq, got: sequenced.ts });
        }
        Ok(())
    }

    /// Runs one unit of the command's phase: restores what the continuation commits of the engine's transient
    /// state, runs the unit, streams the events it released, puts up to 64 KiB of them into the digest and commits
    /// the accounts a fill touched by their trees' roots, or when counting by their counts.
    fn compute(&mut self, continuation: &mut Continuation, input: &CommandInput, mode: Mode) -> UnitReport {
        let phase = continuation.program.phase();
        self.migration = continuation.migration.take();
        let earlier = std::mem::take(&mut continuation.stream.earlier);
        let mut run = Run {
            cmd: input.sequenced(),
            program: &mut continuation.program,
            events: Events::unit(earlier),
            stepping: true,
        };
        match self.run_phase(&mut run) {
            Flow::Next => run.program.advance(),
            Flow::More => {}
            Flow::Done => run.program.finish(),
        }
        if run.program.phase() == Phase::Finish {
            run.events.release_hold();
        }
        let (released, earlier) = run.events.end_unit();
        continuation.stream.earlier = earlier;
        released.iter().for_each(|event| continuation.stream.queue(event, input.bytes()));
        continuation.stream.absorb(&mut continuation.digest, input.bytes(), EVENT_BYTES_PER_UNIT);
        continuation.filled_accounts = self.filled_accounts.committed(mode);
        continuation.migration = self.migration.take();
        UnitReport { phase, drain: false, events: released, reads: UnitReads::default(), restored: None }
    }
}

/// Reads the next input chunk into the entry's digest: the entry's bytes go on from the command's encoding without its
/// closing brace.
fn read_chunk(continuation: &mut Continuation, input: &CommandInput) -> UnitReport {
    let index = continuation.read;
    let chunk = input.chunk(index);
    let last = index + 1 == input.chunks();
    continuation.digest.absorb(if last { &chunk[..chunk.len() - 1] } else { chunk });
    continuation.read += 1;
    if last {
        continuation.program.advance();
    }
    UnitReport { phase: Phase::Input, drain: false, events: Vec::new(), reads: UnitReads::default(), restored: None }
}

/// HALT: closes the entry's events, puts the seal's encoding and the closing brace into the digest and finalises
/// it as d, the command's identity in the log's command prefix.
fn halt(continuation: &mut Continuation, input: &CommandInput) -> UnitReport {
    continuation.stream.close();
    continuation.stream.absorb(&mut continuation.digest, input.bytes(), EVENT_BYTES_PER_UNIT);
    if let Some(seal) = input.seal() {
        continuation.digest.absorb(b",\"seal\":");
        continuation.digest.absorb(seal);
    }
    continuation.digest.absorb(b"}");
    continuation.halted = Some(continuation.digest.clone().finalize());
    UnitReport { phase: Phase::Finish, drain: false, events: Vec::new(), reads: UnitReads::default(), restored: None }
}

/// The place of the weight a period close's allocation unit at `continuation` takes next: none outside the allocation.
pub(crate) fn next_weight_at(continuation: &Continuation) -> Option<u64> {
    let frame = continuation.program.frame();
    match (frame.phase, frame.cursor) {
        (Phase::EmissionAllocate, Some(Cursor::Index(at))) => Some(at),
        (Phase::EmissionAllocate, _) => Some(0),
        _ => None,
    }
}
