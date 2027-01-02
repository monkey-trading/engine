//! Stores the engine states a replay dispute's replays start from, shared by every game a side plays.
//!
//! A follower replays the side's log as it grows, and stores the engine's state at each checkpoint it passes. A game's
//! range runs from its checkpoint's parent. A move therefore replays at most the commands between two checkpoints, not
//! those since a daily snapshot. A replay between commands also stores the state at the start of its round's range, and
//! a spare at each point inside it that stands far enough before the next. The game's next round starts at one of those
//! points, so it replays only its own range. A replay to the command a game narrowed to stores the state before that
//! command. Every round inside the command starts from it, and replays no command at all.
//!
//! Each state is the engine's encoding, compressed with zstd. The states together take at most `STATES_BYTES`. Past
//! that, the state stored or read longest ago goes first. Spare states are treated the same as any other state. The
//! follower's states of old checkpoints therefore go before a running game's spares. A game reads its states every
//! round, so a state a game plays from stays stored.
//!
//! The store also holds the claims each replay between commands computed, by the positions asked for. Games of one
//! checkpoint ask for the same positions in their first round, and again in every round where their opponents claim
//! alike. They compute those claims once, and a game asking while another computes waits for them. Games that narrow to
//! one command replay to it once too. The first stores the state before it, and the others start from that state.
//!
//! Games replay on blocking threads, and a game waits for the replay another game runs to the same claims or command.
//! The store is therefore shared behind locks, not owned by one task. At most `replays_at_once` replays run at once,
//! each holding an engine. The follower's pass and the claims a game computes inside an opening or an answer take a
//! place among them too. A game also holds up to two engines while it computes an opening's claims, the one its replay
//! returns and a copy of it, which the security model states. An opening takes a place among the openings before it
//! loads its engine, and at most `replays_at_once` of them hold one, so the memory that games waiting for a replay hold
//! follows the replay limit, not the number of open games.
//!
//! The states come from the host's files: the log and the daily snapshots. Each round's check that the copy stands at
//! the claim the game agrees bounds what a wrong state can do. A round whose check fails makes the store forget the
//! claims and the state it used. A base whose replay cannot apply the log's next command is false too: the store
//! refuses it, and the replay starts again from an older base.
//!
//! The store can also hold one pinned state. The watcher pins the state of a daily snapshot that it checked against a
//! settled checkpoint of the vault, before the follower's first pass (`watch::dispute::snapshot`). The pinned state
//! counts toward no budget, so no newer state pushes it out. It also stays when the store forgets every other state. No
//! strike can reject a settled checkpoint, so a log cut back or replaced after it still passes through it. The follower
//! can therefore start again from the pinned state. A round's failed check forgets the pinned state, as it forgets any
//! state. So does a replay that rejects the pinned state as a base.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{BufReader, BufWriter};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use anyhow::Context;
use engine_core::Engine;

use crate::dispute::claims::CommandClaim;

/// The most bytes the states take together, compressed: 2 GiB. At 100,000 accounts a state takes about 11 MB, so this
/// holds about 190 states, a small share of the server's memory. The bench measures a state's size
/// (`sequencer::recovery_scale::dispute_bench`).
pub(crate) const STATES_BYTES: usize = 2 * 1024 * 1024 * 1024;
/// The zstd level of a state's encoding. Level 1 compresses a state in about the time its encoding takes.
const LEVEL: i32 = 1;
/// The most sets of claims held: 256, each a few kilobytes, far more than the 16 games that play at once ask for in a
/// round. The set asked for first goes first.
const CLAIM_SETS: usize = 256;
/// The most commands whose replay is ordered: 256, far more than the 16 games that play at once narrow to. The lowest
/// goes first.
const ORDERED_COMMANDS: usize = 256;
/// The most replays that run at once on a server with many cores: four.
const MOST_REPLAYS: usize = 4;
/// The cores a server keeps for its sequencer, its stats worker and its root worker: two.
const CORES_KEPT: usize = 2;

/// Returns how many replays may run at once on a server with `cores` cores: the cores less `CORES_KEPT`, and at most
/// `MOST_REPLAYS`, but at least one. Each replay holds an engine and a core. The follower's pass, and the claims a game
/// computes inside an opening and an answer, count too. A place is never held while a command's lock is taken.
pub(crate) fn replays_at_once(cores: usize) -> usize {
    cores.saturating_sub(CORES_KEPT).clamp(1, MOST_REPLAYS)
}

/// How often a follower passes over its log. A pass reads the log's last segment again. A few seconds behind the log is
/// far less than a checkpoint interval.
pub(crate) const FOLLOW_EVERY: Duration = Duration::from_secs(5);

/// The claims at a set of positions once a replay has computed them, with the position the replay started from. A game
/// computing them holds the lock, so a game asking for the same positions meanwhile waits for them.
pub(crate) type Claimed = Arc<Mutex<Option<(Vec<CommandClaim>, u64)>>>;

/// The lock a replay to one command holds, so a second game asking meanwhile waits. The first replay to the command
/// stores the state before it, and the lock holds the position that replay started from.
pub(crate) type Ordered = Arc<Mutex<Option<u64>>>;

/// The engine's state after a number of commands, and the command prefixes there.
pub(crate) struct State {
    /// The commands applied.
    pub position: u64,
    /// The prefix over the events the replay computed.
    pub prefix: [u8; 32],
    /// The prefix over the events the log's entries carry.
    pub logged: [u8; 32],
    encoded: Vec<u8>,
    used: AtomicU64,
}

impl State {
    /// Returns an engine at this state. Its indexes are rebuilt, as those of a daily snapshot's engine are.
    /// Error cases:
    /// - the encoding does not decode
    pub(crate) fn engine(&self) -> anyhow::Result<Engine> {
        let decoder = zstd::stream::read::Decoder::new(self.encoded.as_slice()).context("starting libzstd")?;
        let mut engine: Engine =
            serde_json::from_reader(BufReader::new(decoder)).context("decoding a replay dispute state")?;
        engine.rebuild_resting();
        engine.restore_indexes();
        Ok(engine)
    }
}

/// The states, by the commands applied.
pub(crate) struct States {
    stored: Mutex<Stored>,
    budget: usize,
    claimed: Mutex<ClaimSets>,
    /// The commands games replay to, each with the lock the first game to ask holds while it replays.
    commands: Mutex<BTreeMap<u64, Ordered>>,
    /// The replays running, which a replay waits on while `limit` run.
    replays: Gate,
    /// The openings holding an engine, which an opening waits on while `limit` hold one.
    openings: Gate,
    /// The most replays that run at once, and the most openings that hold an engine, from the server's cores.
    limit: usize,
    /// The positions of the bases a replay found false. A daily snapshot standing at one starts no replay.
    refused: Mutex<BTreeSet<u64>>,
}

/// A count of the holders of a place, which a holder waits on while a limit hold one.
#[derive(Default)]
struct Gate {
    held: Mutex<usize>,
    freed: Condvar,
    /// The most holders at once, for a test.
    #[cfg(test)]
    most: std::sync::atomic::AtomicUsize,
}

impl Gate {
    /// Waits until fewer than `limit` hold a place, then takes one.
    fn enter(&self, limit: usize) {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        while *held >= limit {
            held = self.freed.wait(held).unwrap_or_else(PoisonError::into_inner);
        }
        *held += 1;
        #[cfg(test)]
        self.most.fetch_max(*held, Ordering::Relaxed);
    }

    /// Gives up a place.
    fn leave(&self) {
        *self.held.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        self.freed.notify_one();
    }
}

/// A replay's place among those running at once, given up when it drops.
pub(crate) struct Replaying<'a>(&'a States);

impl Drop for Replaying<'_> {
    fn drop(&mut self) {
        self.0.replays.leave();
    }
}

/// An opening's place among those holding an engine, given up when it drops. An opening takes it before it loads its
/// engine, so the engines that wait for a place among the replays are no more than the limit.
pub(crate) struct Opening(Arc<States>);

impl Drop for Opening {
    fn drop(&mut self) {
        self.0.openings.leave();
    }
}

/// The sets of claims, by the positions asked for, and the order they were first asked for in.
#[derive(Default)]
struct ClaimSets {
    by_positions: BTreeMap<Vec<u64>, Claimed>,
    asked: VecDeque<Vec<u64>>,
}

#[derive(Default)]
struct Stored {
    /// The history the states belong to, which rises each time the store forgets them all. A replay that started in an
    /// earlier history stores nothing.
    generation: u64,
    by_position: BTreeMap<u64, Arc<State>>,
    bytes: usize,
    /// The state its owner checked against the vault (`States::pin`), if any. It counts toward no budget, and
    /// `States::clear` keeps it.
    pinned: Option<Arc<State>>,
    /// A count that rises at every read, which orders the states by when they were last used.
    clock: u64,
}

impl std::fmt::Debug for States {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (positions, bytes) = self.held();
        f.debug_struct("States").field("positions", &positions).field("bytes", &bytes).finish()
    }
}

impl Default for States {
    fn default() -> Self {
        Self::new(STATES_BYTES)
    }
}

impl States {
    /// Returns an empty store that holds at most `budget` bytes of states.
    pub(crate) fn new(budget: usize) -> Self {
        Self {
            stored: Mutex::default(),
            budget,
            claimed: Mutex::default(),
            commands: Mutex::default(),
            replays: Gate::default(),
            openings: Gate::default(),
            limit: replays_at_once(std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)),
            refused: Mutex::default(),
        }
    }

    /// Returns the most replays that run at once.
    #[cfg(test)]
    pub(crate) fn replay_limit(&self) -> usize {
        self.limit
    }

    /// Waits until fewer than the limit of replays run, then returns this one's place among them.
    pub(crate) fn replaying(&self) -> Replaying<'_> {
        self.replays.enter(self.limit);
        Replaying(self)
    }

    /// Returns the most openings that held an engine at once.
    #[cfg(test)]
    pub(crate) fn most_openings(&self) -> usize {
        self.openings.most.load(Ordering::Relaxed)
    }

    /// Waits until fewer than the limit of openings hold an engine, then returns this one's place among them. An
    /// opening takes it before a command's lock or a place among the replays, and holds neither while it waits here, so
    /// no opening waits on another through them.
    pub(crate) fn opening(self: &Arc<Self>) -> Opening {
        self.openings.enter(self.limit);
        Opening(self.clone())
    }

    /// Returns the lock a replay to the command at `seq` holds, so a second game asking meanwhile waits and then starts
    /// from the state the first stored. Past `ORDERED_COMMANDS` commands, the lowest goes.
    pub(crate) fn command(&self, seq: u64) -> Ordered {
        let mut commands = self.commands.lock().unwrap_or_else(PoisonError::into_inner);
        if !commands.contains_key(&seq) && commands.len() == ORDERED_COMMANDS {
            commands.pop_first();
        }
        commands.entry(seq).or_default().clone()
    }

    /// Returns the slot of the claims at `positions`, empty until a replay fills it. Past `CLAIM_SETS`, the set asked
    /// for first goes.
    pub(crate) fn claims_at(&self, positions: &[u64]) -> Claimed {
        let mut claimed = self.claimed.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(slot) = claimed.by_positions.get(positions) {
            return slot.clone();
        }
        if claimed.asked.len() == CLAIM_SETS
            && let Some(first) = claimed.asked.pop_front()
        {
            claimed.by_positions.remove(&first);
        }
        let slot = Claimed::default();
        claimed.by_positions.insert(positions.to_vec(), slot.clone());
        claimed.asked.push_back(positions.to_vec());
        slot
    }

    /// Returns the newest state at or before `position`, and counts it as used. The pinned state is among those it
    /// may return.
    pub(crate) fn before(&self, position: u64) -> Option<Arc<State>> {
        let mut held = self.stored.lock().unwrap_or_else(PoisonError::into_inner);
        held.clock += 1;
        let clock = held.clock;
        let stored = held.by_position.range(..=position).next_back().map(|(_, state)| state.clone());
        let pinned = held.pinned.clone().filter(|pinned| pinned.position <= position);
        let state = stored.into_iter().chain(pinned).max_by_key(|state| state.position)?;
        state.used.store(clock, Ordering::Relaxed);
        Some(state)
    }

    /// Pins `engine`'s state after `position` commands, with the prefixes there, in place of any state pinned before.
    /// Replays then start from it, as from any state stored there, until a replay or a round's check forgets it. The
    /// caller must have checked the state against a settled checkpoint that the vault holds. The function `clear`
    /// relies on that. No strike can reject a settled checkpoint, so every history of the log that the vault accepts
    /// passes through it.
    /// Error cases:
    /// - the engine does not encode
    pub(crate) fn pin(
        &self,
        position: u64,
        engine: &Engine,
        (prefix, logged): ([u8; 32], [u8; 32]),
    ) -> anyhow::Result<()> {
        let encoded = encode(engine)?;
        let mut held = self.stored.lock().unwrap_or_else(PoisonError::into_inner);
        held.clock += 1;
        let state = State { position, prefix, logged, used: AtomicU64::new(held.clock), encoded };
        held.pinned = Some(Arc::new(state));
        Ok(())
    }

    /// Returns the position of the pinned state, if one is pinned, for a test.
    #[cfg(test)]
    pub(crate) fn pinned(&self) -> Option<u64> {
        self.stored.lock().unwrap_or_else(PoisonError::into_inner).pinned.as_ref().map(|pinned| pinned.position)
    }

    /// Stores `engine`'s state after `position` commands, with the prefixes there, under the history `generation` the
    /// replay read before it started. It stores nothing where a state is stored at that position, where the store has
    /// forgotten that history, or where the state alone is larger than the budget. Past the budget, the states used
    /// longest ago go, never the one just stored. Each state counts the memory its encoding holds.
    /// Error cases:
    /// - the engine does not encode
    pub(crate) fn store(
        &self,
        position: u64,
        engine: &Engine,
        (prefix, logged): ([u8; 32], [u8; 32]),
        generation: u64,
    ) -> anyhow::Result<()> {
        let present = |held: &Stored| held.generation != generation || held.by_position.contains_key(&position);
        if present(&self.stored.lock().unwrap_or_else(PoisonError::into_inner)) {
            return Ok(());
        }
        let encoded = encode(engine)?;
        // A state larger than the whole budget is not stored: replays start from an earlier one.
        if encoded.capacity() > self.budget {
            return Ok(());
        }
        let mut held = self.stored.lock().unwrap_or_else(PoisonError::into_inner);
        // Another replay may have stored this position while this one encoded, or the store forgot the history.
        if present(&held) {
            return Ok(());
        }
        held.clock += 1;
        let state = State { position, prefix, logged, used: AtomicU64::new(held.clock), encoded };
        held.bytes += state.encoded.capacity();
        held.by_position.insert(position, Arc::new(state));
        while held.bytes > self.budget {
            let oldest = held
                .by_position
                .iter()
                .filter(|(at, _)| **at != position)
                .min_by_key(|(_, state)| state.used.load(Ordering::Relaxed))
                .map(|(at, _)| *at);
            let Some(oldest) = oldest else { break };
            let gone = held.by_position.remove(&oldest).expect("a stored state");
            held.bytes -= gone.encoded.capacity();
        }
        Ok(())
    }

    /// Forgets the claims at `positions`, which a round's check proved wrong.
    pub(crate) fn forget_claims(&self, positions: &[u64]) {
        let mut claimed = self.claimed.lock().unwrap_or_else(PoisonError::into_inner);
        claimed.by_positions.remove(positions);
        claimed.asked.retain(|asked| asked != positions);
    }

    /// Forgets the state at `position`, which a round's check proved wrong. When the pinned state is at `position`, it
    /// forgets the pinned state too.
    pub(crate) fn forget(&self, position: u64) {
        let mut held = self.stored.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(gone) = held.by_position.remove(&position) {
            held.bytes -= gone.encoded.capacity();
        }
        held.pinned.take_if(|pinned| pinned.position == position);
    }

    /// Refuses the base after `position` commands, which a replay found false: forgets the state stored there, and
    /// refuses a daily snapshot there for every later replay. The refusal outlives `clear`: a snapshot refused wrongly
    /// costs a replay no more than a start from an older base.
    pub(crate) fn refuse(&self, position: u64) {
        self.refused.lock().unwrap_or_else(PoisonError::into_inner).insert(position);
        self.forget(position);
    }

    /// Whether a replay found the base after `position` commands false.
    pub(crate) fn refused(&self, position: u64) -> bool {
        self.refused.lock().unwrap_or_else(PoisonError::into_inner).contains(&position)
    }

    /// Returns the history the states belong to now. A replay reads it before it starts, and stores its states under
    /// it.
    pub(crate) fn generation(&self) -> u64 {
        self.stored.lock().unwrap_or_else(PoisonError::into_inner).generation
    }

    /// Forgets every state but the pinned one, every set of claims and every ordered command's start, as after the log
    /// the states came from was cut back or replaced. The pinned state stays, because it stands at a settled checkpoint
    /// (`pin`), which every history of the log that the vault accepts passes through.
    pub(crate) fn clear(&self) {
        let mut held = self.stored.lock().unwrap_or_else(PoisonError::into_inner);
        *held = Stored { generation: held.generation + 1, pinned: held.pinned.take(), ..Stored::default() };
        drop(held);
        *self.claimed.lock().unwrap_or_else(PoisonError::into_inner) = ClaimSets::default();
        self.commands.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }

    /// Returns the positions stored and the bytes they take. The pinned state is not among them.
    pub(crate) fn held(&self) -> (Vec<u64>, usize) {
        let held = self.stored.lock().unwrap_or_else(PoisonError::into_inner);
        (held.by_position.keys().copied().collect(), held.bytes)
    }
}

/// Returns `engine`'s encoding, compressed with zstd at `LEVEL`. The encoding's buffer is shrunk to its length.
/// Error cases:
/// - the engine does not encode, or libzstd fails
fn encode(engine: &Engine) -> anyhow::Result<Vec<u8>> {
    let encoder = zstd::stream::write::Encoder::new(Vec::new(), LEVEL).context("starting libzstd")?;
    let mut writer = BufWriter::new(encoder);
    serde_json::to_writer(&mut writer, engine).context("encoding a replay dispute state")?;
    let encoder = writer.into_inner().map_err(|e| anyhow::anyhow!("flushing a replay dispute state: {}", e.error()))?;
    let mut encoded = encoder.finish().context("finishing a replay dispute state")?;
    encoded.shrink_to_fit();
    Ok(encoded)
}

mod follow;
pub(crate) use follow::{Follower, Stopper};

#[cfg(test)]
mod tests;
