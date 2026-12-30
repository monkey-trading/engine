//! The claims a side of a replay dispute posts, computed from its own copy of the log by replaying it from its first
//! command, or from the newest of its daily snapshots before the place it needs: between commands, the state root and
//! the command prefix after a number of them; inside the disputed command, the state root and the continuation's hash
//! after a number of its micro-steps (`Engine::claim_at`); and for the last micro-step, the list an honest side posts
//! and the guest's input, from which the release's guest proves the step (`engine_core::guest`).
//!
//! The prefix is extended over each command with the events the replay computes, not those the copy holds, so a log
//! whose events are false meets claims of the events the commands produce.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail, ensure};
use engine_core::Engine;
use engine_core::eip712::B256;
use engine_core::guest::{Binding, GuestInput};
use engine_core::machine::{Claim, CommandInput, Continuation, InputCommitment};
use engine_core::witness::{Builder, Keep, Listed, WitnessError, honest_lists};

use tracing::warn;

use crate::dispute::play::read_list;
use crate::log::{self, CommandEntry, LogEntry, Stop};
use crate::micro_steps::input_of;

/// A claim between commands: the state root and the command prefix after a number of them, the prefix extended over the
/// events the replay computes; and `logged`, the prefix over the events the copy's entries carry, which differs from it
/// only after an entry whose logged events are not the ones its command produces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CommandClaim {
    pub root: B256,
    pub prefix: B256,
    pub logged: B256,
}

/// A side's log: a directory of segments, or a single file, read from its first command or from a daily snapshot.
#[derive(Clone, Debug)]
pub(crate) struct LogClaims {
    path: PathBuf,
    /// The directory of the side's daily snapshots, which a replay starts from where one stands early enough. A
    /// snapshot is the host's file like the log; what a game agrees at the start of each round checks both
    /// (`play::Side`).
    snapshots: Option<PathBuf>,
}

/// The command a dispute narrowed to: its entry as the copy holds it, its input as the game takes it, and the events a
/// replay computes for it.
pub(crate) struct Disputed {
    pub entry: CommandEntry,
    pub input: CommandInput,
    pub chunked: bool,
}

impl LogClaims {
    /// The log at `path`, a segmented log's directory or one file.
    pub(crate) fn new(path: &Path) -> Self {
        Self { path: path.to_owned(), snapshots: None }
    }

    /// This log, replayed from the newest daily snapshot in `dir` that stands early enough, when one does.
    pub(crate) fn with_snapshots(self, dir: Option<PathBuf>) -> Self {
        Self { snapshots: dir, ..self }
    }

    /// Runs `work` over this log on a blocking thread, as a replay is long work no async task should hold its thread
    /// for.
    /// Error cases:
    /// - `work` fails, or its thread panics
    pub(crate) async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce(&LogClaims) -> anyhow::Result<T> + Send + 'static,
    ) -> anyhow::Result<T> {
        let log = self.clone();
        tokio::task::spawn_blocking(move || work(&log)).await.context("a replay of the log did not finish")?
    }

    /// The claims after each of `positions` commands, in ascending order, by one replay from the log's first command;
    /// after no command, an empty engine's root and the zero prefix.
    /// Error cases:
    /// - `positions` is not ascending, or the log does not hold as many commands as the last
    /// - the log cannot be read, a command does not apply, or an entry's identity cannot be computed
    pub(crate) fn command_claims(&self, positions: &[u64]) -> anyhow::Result<Vec<CommandClaim>> {
        ensure!(positions.is_sorted(), "positions must ascend");
        let (Some(&first), Some(&last)) = (positions.first(), positions.last()) else { return Ok(Vec::new()) };
        let mut claims = Vec::with_capacity(positions.len());
        let mut wanted = positions.iter().copied().peekable();
        self.replay((first, last), |position, engine, (prefix, logged)| {
            while wanted.next_if_eq(&position).is_some() {
                claims.push(CommandClaim { root: B256::from(engine.state_root()), prefix, logged });
            }
        })?;
        ensure!(claims.len() == positions.len(), "the log holds fewer than {last} commands");
        Ok(claims)
    }

    /// The command at `seq` as a publication gives it: its entry's canonical bytes, whether they are published in
    /// chunks, and the I its input makes; read from the log with no replay.
    /// Error cases:
    /// - the log cannot be read, holds no command at `seq`, or its entry cannot be encoded
    pub(crate) fn entry(&self, seq: u64) -> anyhow::Result<(Vec<u8>, bool, InputCommitment)> {
        let mut found = None;
        self.read(seq, |entry| {
            let LogEntry::Command(command) = entry else { return Ok(()) };
            if command.sequenced.seq < seq {
                return Ok(());
            }
            if command.sequenced.seq == seq {
                found = Some(command);
            }
            Err(Stop.into())
        })?;
        let command = found.with_context(|| format!("the log holds no command at seq {seq}"))?;
        let (bytes, chunked) = log::canonical_entry(&command)?;
        let (input, _) = input_of(&command)?;
        Ok((bytes, chunked, input.commitment()))
    }

    /// The engine after the commands before `seq`, the prefix after them, and the command at `seq`.
    /// Error cases:
    /// - the log holds no command at `seq`, or as `command_claims`
    pub(crate) fn before(&self, seq: u64) -> anyhow::Result<(Engine, B256, Disputed)> {
        let mut entry = None;
        let (engine, prefix) = self.replay_with(seq, |command| {
            entry = Some(command.clone());
        })?;
        let entry = entry.with_context(|| format!("the log holds no command at seq {seq}"))?;
        let (input, chunked) = input_of(&entry)?;
        Ok((engine, prefix, Disputed { entry, input, chunked }))
    }

    /// A second engine at `engine`'s state, for a step that runs two from one place: made through the engine's encoding,
    /// as a daily snapshot's engine is, which costs far less than replaying the log again.
    /// Error cases:
    /// - the engine does not encode, or its encoding does not decode
    pub(crate) fn copy(engine: &Engine) -> anyhow::Result<Engine> {
        let bytes = serde_json::to_vec(engine).context("encoding the engine")?;
        let mut copy: Engine = serde_json::from_slice(&bytes).context("decoding the engine's copy")?;
        copy.rebuild_resting();
        copy.restore_indexes();
        Ok(copy)
    }

    /// Replays the log's commands until `position` have applied, from a start no later than `first` commands in,
    /// calling `at` there and after each command with the prefix over the events it computes and the prefix over the
    /// events the entries carry.
    /// Error cases:
    /// - the log holds fewer, or as `command_claims`
    fn replay(
        &self,
        (first, position): (u64, u64),
        mut at: impl FnMut(u64, &mut Engine, (B256, B256)),
    ) -> anyhow::Result<()> {
        let (mut engine, mut prefix, mut applied) = self.base(first);
        let mut logged = prefix;
        at(applied, &mut engine, (B256::from(prefix), B256::from(logged)));
        if position == applied {
            return Ok(());
        }
        self.read(applied, |entry| {
            let LogEntry::Command(command) = entry else { return Ok(()) };
            if command.sequenced.seq < applied {
                return Ok(());
            }
            prefix = extend(&mut engine, &command, prefix)?;
            logged = log::extend_command_prefix(logged, log::command_digest(&command)?);
            applied += 1;
            at(applied, &mut engine, (B256::from(prefix), B256::from(logged)));
            if applied == position { Err(Stop.into()) } else { Ok(()) }
        })?;
        ensure!(applied == position, "the log holds {applied} commands, fewer than {position}");
        Ok(())
    }

    /// Replays the commands before `seq` and hands the one at `seq` to `next`, returning the engine and prefix before it.
    /// Error cases:
    /// - as `replay`
    fn replay_with(&self, seq: u64, mut next: impl FnMut(&CommandEntry)) -> anyhow::Result<(Engine, B256)> {
        let (mut engine, mut prefix, applied) = self.base(seq);
        let mut found = false;
        self.read(applied, |entry| {
            let LogEntry::Command(command) = entry else { return Ok(()) };
            if command.sequenced.seq < applied {
                return Ok(());
            }
            if command.sequenced.seq == seq {
                next(&command);
                found = true;
                return Err(Stop.into());
            }
            prefix = extend(&mut engine, &command, prefix)?;
            Ok(())
        })?;
        ensure!(found, "the log holds no command at seq {seq}");
        Ok((engine, B256::from(prefix)))
    }

    /// The engine, the prefix and the commands applied to stand at no later than `position` commands in: the newest
    /// daily snapshot that does, or an empty engine before the first command. A snapshot that cannot be read gives way
    /// to an older one.
    fn base(&self, position: u64) -> (Engine, [u8; 32], u64) {
        let listed =
            self.snapshots.as_deref().and_then(|dir| crate::daily_snapshots::list(dir).ok()).unwrap_or_default();
        for (offset, path) in listed.iter().rev().filter(|(offset, _)| offset.seq < position) {
            match crate::daily_snapshots::load(path) {
                Ok(snapshot) => match snapshot.carried {
                    Some(carried) if carried.commands == offset.seq + 1 => {
                        return (snapshot.engine, carried.command_prefix.0, carried.commands);
                    }
                    _ => warn!(snapshot = %path.display(), "a daily snapshot carries no replay state at its seq"),
                },
                Err(e) => warn!(snapshot = %path.display(), "a daily snapshot cannot start a dispute's replay: {e:#}"),
            }
        }
        (Engine::new(), [0; 32], 0)
    }

    /// Reads the log in order, from the segment holding seq `from` on, until `visit` stops it.
    /// Error cases:
    /// - the log cannot be read, or `visit` fails with anything but `Stop`
    fn read(&self, from: u64, visit: impl FnMut(LogEntry) -> anyhow::Result<()>) -> anyhow::Result<()> {
        let read = if self.path.is_dir() {
            log::read_from(&self.path, from, visit)
        } else {
            log::read_file(&self.path, visit)
        };
        match read {
            Err(e) if e.is::<Stop>() || e.chain().any(|cause| cause.is::<Stop>()) => Ok(()),
            other => other.with_context(|| format!("replaying the log at {}", self.path.display())),
        }
    }
}

/// Applies `command` to `engine` and extends `prefix` over it with the events the engine computed.
/// Error cases:
/// - the command does not apply, or its identity cannot be computed
fn extend(engine: &mut Engine, command: &CommandEntry, prefix: [u8; 32]) -> anyhow::Result<[u8; 32]> {
    let events = engine.apply(&command.sequenced).with_context(|| format!("seq {}", command.sequenced.seq))?;
    let computed = CommandEntry { events: Some(events), ..command.clone() };
    Ok(log::extend_command_prefix(prefix, log::command_digest(&computed)?))
}

impl Disputed {
    /// HALT's digest d: the identity of the command's entry with the events a replay computes, from `engine`, the state
    /// before it, which it leaves after the command.
    /// Error cases:
    /// - the command does not apply, or its identity cannot be computed
    pub(crate) fn halt(&self, engine: &mut Engine) -> anyhow::Result<B256> {
        let events = engine.apply(&self.entry.sequenced)?;
        let computed = CommandEntry { events: Some(events), ..self.entry.clone() };
        Ok(B256::from(log::command_digest(&computed)?))
    }

    /// INIT, the command's first continuation.
    pub(crate) fn init(&self) -> Continuation {
        let sequenced = self.input.sequenced();
        Continuation::init(sequenced.seq, sequenced.ts, self.input.commitment(), self.chunked)
    }

    /// The claims after each of `steps` micro-steps, ascending, from `engine`, the state before the command, which it
    /// leaves at the last; HALT's for a step past the command's last.
    /// Error cases:
    /// - `steps` is not ascending, or a unit is refused
    pub(crate) fn claims(&self, engine: &mut Engine, steps: &[u64]) -> anyhow::Result<Vec<Claim>> {
        ensure!(steps.is_sorted(), "steps must ascend");
        let mut continuation = self.init();
        let mut taken = 0u64;
        let mut claims = Vec::with_capacity(steps.len());
        for &step in steps {
            while taken < step && continuation.halted().is_none() {
                continuation = engine.step(continuation, &self.input)?.0;
                taken += 1;
            }
            claims.push(Claim { root: B256::from(engine.state_root()), continuation: continuation.hash() });
        }
        Ok(claims)
    }

    /// The unit from step `step`, from `lead` and `whole`, two engines standing at the command's start: `whole` is
    /// left at the step, and the unit's reads give the list an honest side posts and what else its witness gives.
    /// Error cases:
    /// - a unit is refused, or the unit at `step` returns to a horizon restore point, whose witness this does not build
    pub(crate) fn unit(&self, lead: &mut Engine, whole: &mut Engine, step: u64) -> anyhow::Result<Unit> {
        let continuation = self.to_step(whole, step)?;
        // A witness is built over the tree the root commits, so the steps' writes are committed first.
        whole.state_root();
        let before = self.to_step(lead, step)?;
        let (_, report) = lead.step(before, &self.input)?;
        ensure!(report.restored.is_none(), "the unit at step {step} returns to a restore point");
        let (list, keep) = honest_lists(whole, self.input.sequenced().ts, &report.reads);
        Ok(Unit { step, continuation, list, keep })
    }

    /// Returns the guest's input for the first step of a game, under `binding` and with the two lists as posted. The
    /// game's INIT, the command's first continuation, sets `stamp` as its timestamp, which is not the command's. The
    /// guest finds that the bytes the input commitment commits to are no command at that seq and timestamp. It then
    /// states the command malformed. Before it does, the guest checks only the state before the command against the
    /// claim's root. The witness therefore gives that state alone, from `whole`, an engine standing at the command's
    /// start.
    /// Error cases:
    /// - `stamp` is past the range of the engine's timestamps
    pub(crate) fn malformed_input(
        &self,
        whole: &mut Engine,
        (binding, stamp): (Binding, u64),
        posted: [Vec<u8>; 2],
    ) -> anyhow::Result<Vec<u8>> {
        let sequenced = self.input.sequenced();
        let stamp = engine_core::types::Millis::try_from(stamp).context("a timestamp past the engine's range")?;
        let init = Continuation::init(sequenced.seq, stamp, self.input.commitment(), self.chunked);
        // A witness is built over the tree the root commits.
        whole.state_root();
        let witness =
            Builder::new(whole).witness(&init, [Vec::new(), Vec::new()], &Keep::default(), &Default::default());
        Ok(self.guest_input(binding, posted, witness.encode()))
    }

    /// Returns the guest's input encoding. The input holds `binding`, the lists as posted, the command's canonical
    /// bytes and its seal's, and the encoded `witness`.
    fn guest_input(&self, binding: Binding, lists: [Vec<u8>; 2], witness: Vec<u8>) -> Vec<u8> {
        let seal = self.input.seal().map(<[u8]>::to_vec);
        GuestInput { binding, lists, command: self.input.bytes().to_vec(), seal, witness }.encode()
    }

    /// The continuation after `step` units from INIT on `engine`, the state before the command, which it leaves there.
    /// Error cases:
    /// - a unit is refused
    fn to_step(&self, engine: &mut Engine, step: u64) -> anyhow::Result<Continuation> {
        let mut continuation = self.init();
        for _ in 0..step {
            if continuation.halted().is_some() {
                break;
            }
            continuation = engine.step(continuation, &self.input)?.0;
        }
        Ok(continuation)
    }
}

/// The last micro-step of a dispute, as one side's engine stands before it.
pub(crate) struct Unit {
    pub step: u64,
    continuation: Continuation,
    list: Vec<Listed>,
    keep: Keep,
}

impl Unit {
    /// The list an honest side posts, widened as `witness::Builder::prove` widens it to what the step needs, from
    /// `whole`, the engine `Disputed::unit` left at the step.
    /// Error cases:
    /// - the step from the list's witness is rejected, for example for an activation's walk, or for a custody change in
    ///   protocol versions up to `V118`
    pub(crate) fn honest_list(&self, whole: &Engine, disputed: &Disputed) -> anyhow::Result<Vec<Listed>> {
        let lists = [self.list.clone(), Vec::new()];
        let (witness, _) = Builder::new(whole)
            .prove(&self.continuation, &disputed.input, lists, self.keep.clone())
            .map_err(|e: WitnessError| anyhow::anyhow!("the unit at step {} from its witness: {e}", self.step))?;
        Ok(witness.lists()[0].clone())
    }

    /// Returns the guest's input for the step under `binding`, with the two lists as posted in `posted`, the defender's
    /// first. The input is built from `whole`, the engine that `Disputed::unit` left at the step. Its witness is the
    /// one the posted lists give, which `witness::Builder::prove` widens until the step accepts it. The guest then runs
    /// the step from the witness with the lists that the posted bytes contain.
    /// Error cases:
    /// - the step refuses the witness of the posted lists, or they leave out an account whose count the unit changes
    pub(crate) fn input(
        &self,
        whole: &Engine,
        disputed: &Disputed,
        binding: Binding,
        posted: [Vec<u8>; 2],
    ) -> anyhow::Result<Vec<u8>> {
        let lists = posted.each_ref().map(|bytes| read_list(bytes));
        let proved = Builder::new(whole).prove(&self.continuation, &disputed.input, lists.clone(), self.keep.clone());
        let witness = match proved {
            Ok((witness, _)) => witness,
            Err(e) => bail!("the unit at step {} from the posted lists' witness: {e}", self.step),
        };
        ensure!(
            witness.lists() == &lists,
            "the posted lists leave out an account the unit at step {} changes",
            self.step
        );
        Ok(disputed.guest_input(binding, posted, witness.encode()))
    }
}

#[cfg(test)]
mod tests;
