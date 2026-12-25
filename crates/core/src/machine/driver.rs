//! The machine's drivers: `Engine::apply`, which runs every unit of a command in one call, `Engine::step`, which
//! runs one unit from a continuation, and `Engine::claim_at`.

use alloy_primitives::B256;

use crate::command::Sequenced;
use crate::engine::{Engine, SequenceError};
use crate::event::{Event, Events};
use crate::machine::horizon::Verdict;
use crate::machine::{
    Claim, CommandInput, Continuation, EVENT_BYTES_PER_UNIT, Flow, Mode, Phase, Program, Run, StepError, Unit,
    UnitReads, UnitReport,
};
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
        // From `V115` a command the bound says could take a sixteenth of the horizon runs as its count decides.
        match self.foresee(sequenced) {
            Some(Verdict::Refuse { boundary }) => return Ok(vec![self.refuse_trace(sequenced.seq, boundary)]),
            Some(Verdict::Defer { boundary }) => program.locals.defer_at = Some(boundary),
            None => {}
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
        Ok(run.events.into_vec())
    }

    /// Runs one unit of the command `input` holds from `continuation`, this engine holding the state its claim's
    /// root commits, and returns the continuation after it with what the unit did. A unit first puts pending event
    /// bytes into the entry's digest; otherwise it reads an input chunk, runs a unit of the command's phase, or halts.
    /// Every unit but a halted command's moves the continuation on (`units` counts them), so only a step from HALT is
    /// the identity. From `V115` a unit at which the horizon guard is due returns to a restore point (`horizon`) and
    /// says so (`UnitReport::restored`). The input is the one the continuation's I commits, so each chunk a unit
    /// reads is proven against it; a step given one chunk proves it with `verify_chunk`. The engine's derived
    /// indexes must be the ones its state gives, as `apply` needs them: after a decode, those
    /// `Engine::rebuild_resting` and `Engine::restore_indexes` rebuild.
    /// Error cases:
    /// - `input` is not the command the continuation's INIT names
    /// - the continuation names a place no unit resumes from, such as a chunk past the input's last
    /// - at its first phase, the command's seq or stamp is one `apply` refuses
    /// - the unit returns to a restore point at which the bound kept no state
    pub fn step(
        &mut self,
        continuation: Continuation,
        input: &CommandInput,
    ) -> Result<(Continuation, UnitReport), StepError> {
        match self.unit(continuation, input, Mode::Prove)? {
            Unit::Ran(continuation, report) => Ok((continuation, report)),
            Unit::Due(..) => unreachable!("a proving unit takes the return itself"),
        }
    }

    /// Runs one unit as `step` does, proving, or for `apply`'s count counting (`horizon::Mode`), which stops where
    /// the guard is due and hands back the verdict there.
    /// Error cases:
    /// - as `step`
    pub(crate) fn unit(
        &mut self,
        mut continuation: Continuation,
        input: &CommandInput,
        mode: Mode,
    ) -> Result<Unit, StepError> {
        let sequenced = input.sequenced();
        if input.commitment() != continuation.input
            || (sequenced.seq, sequenced.ts) != (continuation.seq, continuation.ts)
        {
            return Err(StepError::InputMismatch);
        }
        if !continuation.well_formed(input) || !self.admits(&continuation) {
            return Err(StepError::Malformed);
        }
        if continuation.halted.is_some() {
            let report = UnitReport {
                phase: Phase::Finish,
                drain: false,
                events: Vec::new(),
                reads: UnitReads::default(),
                restored: None,
            };
            return Ok(Unit::Ran(continuation, report));
        }
        // At a catch-up boundary's start past the first, the guard's latest restore point moves here where there is
        // room, before the guard is read.
        if continuation.at_boundary_start() {
            self.keep_boundary(&mut continuation, mode, input);
        }
        let report = if continuation.guard_due(self.horizon) {
            if mode == Mode::Count {
                let verdict = continuation.verdict().0;
                return Ok(Unit::Due(continuation, verdict));
            }
            let (restored, refusal) = self.return_to_restore_point(&mut continuation, input)?;
            let mut report = match refusal {
                Some(event) => {
                    continuation.stream.absorb(&mut continuation.digest, input.bytes(), EVENT_BYTES_PER_UNIT);
                    let reads = UnitReads::default();
                    UnitReport { phase: Phase::Finish, drain: false, events: vec![event], reads, restored: None }
                }
                None => self.compute(&mut continuation, input, mode),
            };
            report.restored = restored;
            report
        } else if !continuation.stream.pending.is_empty() {
            continuation.stream.absorb(&mut continuation.digest, input.bytes(), EVENT_BYTES_PER_UNIT);
            let phase = continuation.program.phase();
            UnitReport { phase, drain: true, events: Vec::new(), reads: UnitReads::default(), restored: None }
        } else {
            match continuation.program.phase() {
                Phase::Input => read_chunk(&mut continuation, input),
                Phase::Finish => {
                    self.restore_states = Default::default();
                    halt(&mut continuation, input)
                }
                phase => {
                    if phase == Phase::Begin {
                        self.check_sequence(sequenced)?;
                        self.open_guard(&mut continuation, mode, input);
                    }
                    self.compute(&mut continuation, input, mode)
                }
            }
        };
        continuation.units += 1;
        Ok(Unit::Ran(continuation, report))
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

    /// Whether this engine's state is one `continuation`'s locals can belong to: an emission close under way only of
    /// the engine's open period, at its budget, closing to the later period the command's stamp is in.
    fn admits(&self, continuation: &Continuation) -> bool {
        let Some(close) = continuation.program.locals.emission.as_ref() else { return true };
        self.emissions.as_ref().is_some_and(|emissions| {
            let schedule = emissions.schedule;
            emissions.period == close.open
                && close.current > close.open
                && schedule.period_at(continuation.ts) == Some(close.current)
                && close.budget.0 == schedule.budget(close.open)
        })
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
    /// state, runs the unit, streams the events it released and puts up to 64 KiB of them into the digest. Only a
    /// proving unit records its reads.
    fn compute(&mut self, continuation: &mut Continuation, input: &CommandInput, mode: Mode) -> UnitReport {
        let phase = continuation.program.phase();
        self.command_ms = continuation.ts;
        self.filled_accounts = std::mem::take(&mut continuation.filled_accounts);
        // A decoded engine rebuilds its derived indexes before the unit's reads are recorded.
        self.ensure_hot_indexes();
        if mode == Mode::Prove {
            self.start_reads();
        }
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
        continuation.filled_accounts = std::mem::take(&mut self.filled_accounts);
        let reads = if mode == Mode::Prove { self.take_reads() } else { UnitReads::default() };
        UnitReport { phase, drain: false, events: released, reads, restored: None }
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
