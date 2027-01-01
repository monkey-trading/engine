//! Computes the claims a side of a replay dispute posts, by replaying its own copy of the log. A replay starts from the
//! newest state the side stored (`dispute::states`), or daily snapshot, before the place it needs. With neither, it
//! starts from the log's first command. The claims are these:
//! - between commands, the state root and the command prefix after a number of them;
//! - inside the disputed command, the state root and the continuation's hash after a number of its micro-steps
//!   (`Engine::claim_at`);
//! - for the last micro-step, the list an honest side posts and the guest's input, from which the release's guest
//!   proves the step (`engine_core::guest`).
//!
//! The prefix is extended over each command with the events the replay computes, not those the copy holds, so a log
//! whose events are false meets claims of the events the commands produce.

use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError};

use anyhow::{Context, bail, ensure};
use engine_core::Engine;
use engine_core::eip712::B256;
use engine_core::event::Event;
use engine_core::guest::{Binding, GuestInput};
use engine_core::machine::{Claim, CommandInput, Continuation, InputCommitment};
use engine_core::witness::{Builder, Keep, Listed, WitnessError, honest_lists};

use tracing::warn;

use crate::dispute::play::read_list;
use crate::dispute::states::States;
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
    /// The states the side stores. A replay starts from the newest one before the place it needs, unless a daily snapshot
    /// stands later.
    states: Option<Arc<States>>,
    /// The fewest commands between two points of a round for the state at the first to be stored as a spare:
    /// `POINT_STATES_APART`, or fewer in a test over a short log.
    spares_apart: u64,
}

/// The fewest commands between two points of a round for the state at the first to be stored as a spare. A round
/// stores a spare at each of its 15 points that stands this far before the next, and its next round reads one. Only
/// past this distance does replaying the commands that spare saves take longer, on average, than encoding the spares.
const POINT_STATES_APART: u64 = 4_096;

/// The command prefixes after a number of commands: over the events the replay computed, and over those the log's
/// entries carry.
type Prefixes = ([u8; 32], [u8; 32]);

/// The mark on a replay's error when a command the log holds did not apply to the base the replay started from, after
/// the number of commands it holds. The base is false: a daily snapshot or a stored state the host's files gave. A
/// replay that meets it refuses that base and starts again from an older one.
#[derive(Debug)]
struct FalseBase(u64);

impl std::fmt::Display for FalseBase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the log's next command does not apply to the replay's base after {} commands", self.0)
    }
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
        Self { path: path.to_owned(), snapshots: None, states: None, spares_apart: POINT_STATES_APART }
    }

    /// Returns this log, storing a round's spares at points `apart` commands apart, for a test over a short log.
    #[cfg(test)]
    pub(crate) fn with_spares_apart(self, apart: u64) -> Self {
        Self { spares_apart: apart, ..self }
    }

    /// Returns this log, replayed from the states in `states`. Its replays store the states they pass at a round's
    /// start, spares at its points far enough apart, and the state before the command a game narrows to.
    pub(crate) fn with_states(self, states: Arc<States>) -> Self {
        Self { states: Some(states), ..self }
    }

    /// Waits for a place among the replays running at once, when this log has stored states. The place is given up when
    /// it drops.
    pub(crate) fn replaying(&self) -> Option<crate::dispute::states::Replaying<'_>> {
        self.states.as_ref().map(|states| states.replaying())
    }

    /// Returns the states this log's replays start from, for a test.
    #[cfg(test)]
    pub(crate) fn states(&self) -> Option<Arc<States>> {
        self.states.clone()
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

    /// Returns the claims after each of `positions` commands, in ascending order, by one replay from the newest state
    /// before the first. After no command, a claim is an empty engine's root with the zero prefix. With stored states, a
    /// set of positions another game asked for is computed once. A base whose next commands do not apply is rejected, and
    /// the replay starts again from an older one.
    /// Error cases:
    /// - `positions` is not ascending, or the log does not hold as many commands as the last
    /// - the log cannot be read, or an entry's identity cannot be computed
    /// - a command does not apply to the empty engine, or, without stored states, to any base
    pub(crate) fn command_claims(&self, positions: &[u64]) -> anyhow::Result<Vec<CommandClaim>> {
        ensure!(positions.is_sorted(), "positions must ascend");
        let Some(states) = &self.states else { return self.replay_claims(positions).map(|(claims, _)| claims) };
        // A game asking for positions another game is computing waits, then takes the claims that game computed.
        let slot = states.claims_at(positions);
        let mut slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((claims, _)) = slot.as_ref() {
            return Ok(claims.clone());
        }
        let (claims, started) = loop {
            let e = match self.replay_claims(positions) {
                Ok(replayed) => break replayed,
                Err(e) => e,
            };
            let Some(&FalseBase(base)) = e.downcast_ref() else { return Err(e) };
            self.refuse(base, &e);
            // The states this replay stored came from the false base.
            positions.iter().for_each(|&position| states.forget(position));
        };
        *slot = Some((claims.clone(), started));
        Ok(claims)
    }

    /// Returns the claims after each of `positions` commands, in ascending order, each with the inputs digest after the
    /// commands and the input counters behind it. The replay starts from the newest stored state or daily snapshot this
    /// log has, or from the first command when it has neither. Its callers build the log with `LogClaims::new`, so
    /// their replays start from the first command. The function stores no state.
    /// Error cases:
    /// - as `command_claims`, but a base whose next command does not apply fails the call, with no retry from an older
    ///   one
    pub(crate) fn command_states(
        &self,
        positions: &[u64],
    ) -> anyhow::Result<Vec<(CommandClaim, B256, crate::sequencer::replay::Counters)>> {
        ensure!(positions.is_sorted(), "positions must ascend");
        let (Some(&first), Some(&last)) = (positions.first(), positions.last()) else { return Ok(Vec::new()) };
        let mut states = Vec::with_capacity(positions.len());
        let mut wanted = positions.iter().copied().peekable();
        self.replay((first, last), |position, engine, (prefix, logged)| {
            while wanted.next_if_eq(&position).is_some() {
                let claim = CommandClaim { root: B256::from(engine.state_root()), prefix, logged };
                let counters = crate::sequencer::replay::counters_of(engine);
                states.push((claim, engine.inputs_digest(), counters));
            }
        })?;
        ensure!(states.len() == positions.len(), "the log holds fewer than {last} commands");
        Ok(states)
    }

    /// Refuses `base`, the position of a base a replay found false (`FalseBase`): the store forgets the state there and
    /// refuses the daily snapshot there, so the next replay starts from an older base.
    fn refuse(&self, base: u64, e: &anyhow::Error) {
        warn!(base, "a replay dispute's replay starts again from an older base: {e:#}");
        if let Some(states) = &self.states {
            states.refuse(base);
        }
    }

    /// Returns the claims after each of `positions` commands, in ascending order, by one replay, and the position the
    /// replay started from. With stored states, it stores the state at the first position, and a spare at each later
    /// one before the last that stands at least `spares_apart` commands before the next. The game's next round
    /// starts at one of them, and replays only its own range.
    /// Error cases:
    /// - as `command_claims`
    fn replay_claims(&self, positions: &[u64]) -> anyhow::Result<(Vec<CommandClaim>, u64)> {
        let (Some(&first), Some(&last)) = (positions.first(), positions.last()) else { return Ok((Vec::new(), 0)) };
        let mut claims = Vec::with_capacity(positions.len());
        let mut wanted = positions.iter().copied().peekable();
        let mut stored = Ok(());
        let generation = self.states.as_ref().map_or(0, |states| states.generation());
        // The positions whose state is worth storing as a spare: the next stands far enough on that replaying to it
        // costs more than encoding the state.
        let worth: Vec<u64> =
            positions.windows(2).filter(|pair| pair[1] - pair[0] >= self.spares_apart).map(|pair| pair[0]).collect();
        let started = self.replay((first, last), |position, engine, (prefix, logged)| {
            if let Some(states) = &self.states
                && stored.is_ok()
            {
                let prefixes = (prefix.0, logged.0);
                if position == first || worth.contains(&position) {
                    stored = states.store(position, engine, prefixes, generation);
                }
            }
            while wanted.next_if_eq(&position).is_some() {
                claims.push(CommandClaim { root: B256::from(engine.state_root()), prefix, logged });
            }
        })?;
        ensure!(claims.len() == positions.len(), "the log holds fewer than {last} commands");
        stored?;
        Ok((claims, started))
    }

    /// Forgets what a round's failed check proved wrong: the claims at `positions` and the states stored at them. It
    /// refuses the base the replay of them started from, a stored state or a daily snapshot, so the next round starts
    /// from an older one.
    pub(crate) fn forget_round(&self, positions: &[u64]) {
        let Some(states) = &self.states else { return };
        let slot = states.claims_at(positions);
        let started = slot.lock().unwrap_or_else(PoisonError::into_inner).take().map(|(_, started)| started);
        states.forget_claims(positions);
        for &position in positions {
            states.forget(position);
        }
        if let Some(started) = started.filter(|&started| started > 0) {
            states.refuse(started);
        }
    }

    /// Forgets what a round's failed check at its end proved wrong: the claims at `positions` and the states stored at
    /// the points past the first. Only where the start does not stand at the agreed claim (`start_agreed`) does it also
    /// forget the states at the start and before it, as `forget_round` does.
    pub(crate) fn forget_past_start(&self, positions: &[u64], start_agreed: bool) {
        if !start_agreed {
            return self.forget_round(positions);
        }
        let Some(states) = &self.states else { return };
        let slot = states.claims_at(positions);
        slot.lock().unwrap_or_else(PoisonError::into_inner).take();
        states.forget_claims(positions);
        for &position in positions.iter().skip(1) {
            states.forget(position);
        }
    }

    /// Forgets what a round's failed check inside the command at `seq` proved wrong: the state stored before the
    /// command. It refuses the base the replay to it started from, as `forget_round` does.
    pub(crate) fn forget_command(&self, seq: u64) {
        let Some(states) = &self.states else { return };
        let ordered = states.command(seq);
        let started = ordered.lock().unwrap_or_else(PoisonError::into_inner).take();
        states.forget(seq);
        if let Some(started) = started.filter(|&started| started > 0) {
            states.refuse(started);
        }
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
        // A second game narrowed to the command waits for the first's replay, then starts from the state it stored. Once
        // that state is stored, a game starts from it at once. A game that waited for the lock looks for the state again
        // once it holds the lock, as the first game may have stored it meanwhile.
        let stored = |states: &Arc<States>| states.before(seq).is_some_and(|state| state.position == seq);
        let ordered = self.states.as_ref().filter(|states| !stored(states)).map(|states| states.command(seq));
        let mut first = ordered.as_ref().map(|lock| lock.lock().unwrap_or_else(PoisonError::into_inner));
        if self.states.as_ref().is_some_and(stored) {
            first = None;
        }
        let generation = self.states.as_ref().map_or(0, |states| states.generation());
        let mut entry = None;
        let (engine, (prefix, logged), started) = loop {
            let e = match self.replay_with(seq, |command| entry = Some(command.clone())) {
                Ok(replayed) => break replayed,
                Err(e) => e,
            };
            let Some(&FalseBase(base)) = e.downcast_ref() else { return Err(e) };
            self.refuse(base, &e);
        };
        let entry = entry.with_context(|| format!("the log holds no command at seq {seq}"))?;
        // Every round inside the command starts here, so later ones replay no command.
        if let (Some(states), Some(first)) = (&self.states, first.as_mut()) {
            states.store(seq, &engine, (prefix, logged), generation)?;
            **first = Some(started);
        }
        let prefix = B256::from(prefix);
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

    /// Replays the log's commands until `position` have applied, from a start no later than `first` commands in. It
    /// calls `at` at the start and after each command, with the prefix over the events the replay computes and the
    /// prefix over the events the entries carry. Returns the position the replay started from.
    /// Error cases:
    /// - the log holds fewer, or as `command_claims`
    /// - with stored states, a command does not apply to a base after the first command, marked `FalseBase`
    fn replay(
        &self,
        (first, position): (u64, u64),
        mut at: impl FnMut(u64, &mut Engine, (B256, B256)),
    ) -> anyhow::Result<u64> {
        let _replaying = self.states.as_ref().map(|states| states.replaying());
        let (mut engine, mut prefix, mut logged, mut applied) = self.base(first);
        let started = applied;
        at(applied, &mut engine, (B256::from(prefix), B256::from(logged)));
        if position == applied {
            return Ok(started);
        }
        let mut unapplied = false;
        let read = self.read(applied, |entry| {
            let LogEntry::Command(command) = entry else { return Ok(()) };
            if command.sequenced.seq < applied {
                return Ok(());
            }
            prefix = extend(&mut engine, &command, prefix).inspect_err(|_| unapplied = true)?;
            logged = log::extend_command_prefix(logged, log::command_digest(&command)?);
            applied += 1;
            at(applied, &mut engine, (B256::from(prefix), B256::from(logged)));
            if applied == position { Err(Stop.into()) } else { Ok(()) }
        });
        self.mark_false_base(read, unapplied, started)?;
        ensure!(applied == position, "the log holds {applied} commands, fewer than {position}");
        Ok(started)
    }

    /// Replays the commands before `seq` and hands the one at `seq` to `next`. Returns the engine before it, the
    /// prefixes there over the events the replay computed and over those the entries carry, and the position the replay
    /// started from.
    /// Error cases:
    /// - as `replay`
    fn replay_with(&self, seq: u64, mut next: impl FnMut(&CommandEntry)) -> anyhow::Result<(Engine, Prefixes, u64)> {
        let _replaying = self.states.as_ref().map(|states| states.replaying());
        let (mut engine, mut prefix, mut logged, applied) = self.base(seq);
        let (mut found, mut unapplied) = (false, false);
        let read = self.read(applied, |entry| {
            let LogEntry::Command(command) = entry else { return Ok(()) };
            if command.sequenced.seq < applied {
                return Ok(());
            }
            if command.sequenced.seq == seq {
                next(&command);
                found = true;
                return Err(Stop.into());
            }
            prefix = extend(&mut engine, &command, prefix).inspect_err(|_| unapplied = true)?;
            logged = log::extend_command_prefix(logged, log::command_digest(&command)?);
            Ok(())
        });
        self.mark_false_base(read, unapplied, applied)?;
        ensure!(found, "the log holds no command at seq {seq}");
        Ok((engine, (prefix, logged), applied))
    }

    /// Returns `read`, a replay's read of the log from the base after `base` commands, marked `FalseBase` where a command
    /// did not apply (`unapplied`) to a base after the first command. Only a log with stored states marks it, as only
    /// their store can refuse the base and so take an older one.
    fn mark_false_base(&self, read: anyhow::Result<()>, unapplied: bool, base: u64) -> anyhow::Result<()> {
        read.map_err(|e| if unapplied && base > 0 && self.states.is_some() { e.context(FalseBase(base)) } else { e })
    }

    /// Returns the engine, the prefixes and the commands applied to stand at no later than `position` commands in. It is
    /// the newest start that can be read among the newest state stored there and the daily snapshots there, newest
    /// first, leaving out a snapshot the store refuses. With none, it is an empty engine before the first command.
    pub(super) fn base(&self, position: u64) -> (Engine, [u8; 32], [u8; 32], u64) {
        let listed =
            self.snapshots.as_deref().and_then(|dir| crate::daily_snapshots::list(dir).ok()).unwrap_or_default();
        let mut state = self.states.as_ref().and_then(|states| states.before(position));
        // A snapshot a replay found false stands after its last command, at the position the store refuses.
        let refused =
            |offset: &crate::log::Offset| self.states.as_ref().is_some_and(|states| states.refused(offset.seq + 1));
        for (offset, path) in listed.iter().rev().filter(|(offset, _)| offset.seq < position && !refused(offset)) {
            // The state stands at or after every snapshot from here on, so it is tried first.
            if let Some(stored) = state.take_if(|stored| stored.position > offset.seq) {
                match stored.engine() {
                    Ok(engine) => return (engine, stored.prefix, stored.logged, stored.position),
                    Err(e) => {
                        warn!(position = stored.position, "a stored state cannot start a dispute's replay: {e:#}")
                    }
                }
            }
            match crate::daily_snapshots::load(path) {
                Ok(snapshot) => match snapshot.carried {
                    Some(carried) if carried.commands == offset.seq + 1 => {
                        let prefix = carried.command_prefix.0;
                        return (snapshot.engine, prefix, prefix, carried.commands);
                    }
                    _ => warn!(snapshot = %path.display(), "a daily snapshot carries no replay state at its seq"),
                },
                Err(e) => warn!(snapshot = %path.display(), "a daily snapshot cannot start a dispute's replay: {e:#}"),
            }
        }
        if let Some(stored) = state {
            match stored.engine() {
                Ok(engine) => return (engine, stored.prefix, stored.logged, stored.position),
                Err(e) => warn!(position = stored.position, "a stored state cannot start a dispute's replay: {e:#}"),
            }
        }
        (Engine::new(), [0; 32], [0; 32], 0)
    }

    /// Reads the log in order, from the segment holding seq `from` on, until `visit` stops it.
    /// Error cases:
    /// - the log cannot be read, or `visit` fails with anything but `Stop`
    pub(super) fn read(&self, from: u64, visit: impl FnMut(LogEntry) -> anyhow::Result<()>) -> anyhow::Result<()> {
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
pub(super) fn extend(engine: &mut Engine, command: &CommandEntry, prefix: [u8; 32]) -> anyhow::Result<[u8; 32]> {
    let events = engine.apply(&command.sequenced).with_context(|| format!("seq {}", command.sequenced.seq))?;
    extended(command, events, prefix)
}

/// Returns `prefix` extended over `command` with `events`, the events a replay computed for it.
/// Error cases:
/// - the identity of the command with those events cannot be computed
pub(super) fn extended(command: &CommandEntry, events: Vec<Event>, prefix: [u8; 32]) -> anyhow::Result<[u8; 32]> {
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
