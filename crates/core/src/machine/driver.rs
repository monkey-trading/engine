//! The machine's drivers: `Engine::apply`, which runs every unit of a command in one call, `Engine::step`, which
//! runs one unit from a continuation, and `Engine::claim_at`.

use alloy_primitives::B256;

use crate::command::{Command, Sequenced};
use crate::engine::{Engine, SequenceError};
use crate::event::{Event, Events};
use crate::machine::{
    Claim, CommandInput, Continuation, EVENT_BYTES_PER_UNIT, Flow, Phase, Program, Run, StepError, UnitReads,
    UnitReport,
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
    /// the identity. The input is the one the continuation's I commits, so each chunk a unit reads is proven against
    /// it; a step given one chunk proves it with `verify_chunk`. The engine's derived indexes must be the ones its
    /// state gives, as `apply` needs them: after a decode, those `Engine::rebuild_resting` and
    /// `Engine::restore_indexes` rebuild.
    /// Error cases:
    /// - `input` is not the command the continuation's INIT names
    /// - the continuation names a place no unit resumes from, such as a chunk past the input's last
    /// - at its first phase, the command's seq or stamp is one `apply` refuses
    pub fn step(
        &mut self,
        mut continuation: Continuation,
        input: &CommandInput,
    ) -> Result<(Continuation, UnitReport), StepError> {
        let sequenced = input.sequenced();
        if input.commitment() != continuation.input
            || (sequenced.seq, sequenced.ts) != (continuation.seq, continuation.ts)
        {
            return Err(StepError::InputMismatch);
        }
        if !continuation.well_formed(input) || !self.admits(&continuation, &sequenced.cmd) {
            return Err(StepError::Malformed);
        }
        if continuation.halted.is_some() {
            let report =
                UnitReport { phase: Phase::Finish, drain: false, events: Vec::new(), reads: UnitReads::default() };
            return Ok((continuation, report));
        }
        let report = if !continuation.stream.pending.is_empty() {
            continuation.stream.absorb(&mut continuation.digest, input.bytes(), EVENT_BYTES_PER_UNIT);
            let phase = continuation.program.phase();
            UnitReport { phase, drain: true, events: Vec::new(), reads: UnitReads::default() }
        } else {
            match continuation.program.phase() {
                Phase::Input => read_chunk(&mut continuation, input),
                Phase::Finish => halt(&mut continuation, input),
                phase => {
                    if phase == Phase::Begin {
                        self.check_sequence(sequenced)?;
                    }
                    self.compute(&mut continuation, input)
                }
            }
        };
        continuation.units += 1;
        Ok((continuation, report))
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

    /// Whether this engine's state is one `continuation`'s locals can belong to, for `cmd`: an emission close under
    /// way only of the engine's open period, at its budget, closing to the later period the command's stamp is in; and
    /// each other walk under way one its next unit can take from here (`Engine::admits_notes_settle`,
    /// `admits_staking_close`, `admits_voted_walk`, `admits_terms_change` and `admits_binary_settlement`).
    fn admits(&self, continuation: &Continuation, cmd: &Command) -> bool {
        let (locals, now) = (&continuation.program.locals, continuation.ts);
        let emission_fits = locals.emission.as_ref().is_none_or(|close| {
            self.emissions.as_ref().is_some_and(|emissions| {
                let schedule = emissions.schedule;
                emissions.period == close.open
                    && close.current > close.open
                    && schedule.period_at(now) == Some(close.current)
                    && close.budget.0 == schedule.budget(close.open)
            })
        });
        let voted_fits = locals.voted.as_ref().is_none_or(|walk| match cmd {
            Command::ApplyProposal(voted) => self.admits_voted_walk(voted, walk, now),
            _ => false,
        });
        emission_fits
            && voted_fits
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
    /// state, runs the unit, streams the events it released and puts up to 64 KiB of them into the digest.
    fn compute(&mut self, continuation: &mut Continuation, input: &CommandInput) -> UnitReport {
        let phase = continuation.program.phase();
        self.command_ms = continuation.ts;
        self.filled_accounts = std::mem::take(&mut continuation.filled_accounts);
        // A decoded engine rebuilds its derived indexes before the unit's reads are recorded.
        self.ensure_hot_indexes();
        self.start_reads();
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
        UnitReport { phase, drain: false, events: released, reads: self.take_reads() }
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
    UnitReport { phase: Phase::Input, drain: false, events: Vec::new(), reads: UnitReads::default() }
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
    UnitReport { phase: Phase::Finish, drain: false, events: Vec::new(), reads: UnitReads::default() }
}
