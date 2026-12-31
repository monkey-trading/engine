//! The signed evidence the watcher holds, kept as it saw it, each kind in a file of its own: the log heads the
//! operator's stream carried and those it read from `LogHeads`' posts (`Heads`), and the v2 answers and frames a client
//! handed it (`Answers`). A proof that two signed artefacts conflict needs both. One line of JSON each, written whole
//! and synced, in the order they arrived; an item already in the file's last lines, whole, is not written again, and
//! two that differ in any field are both kept. An item that could not be written stays queued and is written at the
//! next poll, with Warning `watch_evidence_failed` until it is. The latest items are held in memory by signer epoch and
//! seq, those of the file's last lines from a start, for a proof to find, and each is fresh once. The v2 frames the
//! operator's stream carries that a chain point signs, and a client's lines the copy leaves to memory, are held apart,
//! in memory only (`Frames`), and kept once another history meets them at their seq; `prove::intake` says when else a
//! client's line held is kept.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{BufReader, Write};
use std::path::Path;

use anyhow::Context;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tracing::{info, warn};

use crate::log_heads::SignedHead;
use crate::watch::lines::{Read, read_line};
use crate::watch::prove::artefact::Source;
use crate::watch::prove::artefact::{Kind, Signed};

/// What the watcher keeps as evidence: its file, what one item is called, the signer epoch and seq it is held by, and
/// whether one item held makes another redundant.
pub(super) trait Evidence: Serialize + DeserializeOwned + Clone + PartialEq {
    const FILE: &'static str;
    const WHAT: &'static str;
    fn key(&self) -> (u64, u64);
    /// Whether `self`, held, proves all `other` would: by default only when they are the same.
    fn covers(&self, other: &Self) -> bool {
        self == other
    }
    /// Whether the item comes from a client, whose items may take only a share of the places held.
    fn from_client(&self) -> bool {
        false
    }
}

impl Evidence for SignedHead {
    const FILE: &'static str = "heads.jsonl";
    const WHAT: &'static str = "signed head";
    fn key(&self) -> (u64, u64) {
        (self.epoch, self.head.head.seq)
    }
}

impl Evidence for Signed {
    const FILE: &'static str = "answers.jsonl";
    const WHAT: &'static str = "v2 answer or frame";
    fn key(&self) -> (u64, u64) {
        (self.epoch, self.seq)
    }
    fn from_client(&self) -> bool {
        self.source == Source::Client
    }
    /// A v2 answer or frame proves what any other naming the same history does, the same turn assignment included, as
    /// long as it carries both halves wherever the other does: one is held for each, however many the stream carries
    /// while its head stands still.
    fn covers(&self, other: &Self) -> bool {
        let named = |signed: &Self| (signed.epoch, signed.seq, signed.prefix, signed.turn, signed.position);
        let v2 = |signed: &Self| matches!(signed.kind, Kind::Answer | Kind::Frame);
        self == other || (v2(self) && v2(other) && named(self) == named(other) && (self.hybrid() || !other.hybrid()))
    }
}

/// The signed heads the watcher keeps.
pub(super) type Heads = Kept<SignedHead>;
/// The v2 answers and frames a client handed the watcher.
pub(super) type Answers = Kept<Signed>;
/// The v2 frames the operator's stream carried that a chain point signs, and a client's lines the copy leaves to
/// memory.
pub(super) type Frames = Holding<Signed>;

/// How many of the latest lines are remembered to keep an item from being written twice.
const REMEMBERED: usize = 4096;
/// How many of the latest items are held by signer epoch and seq, at about 5 to 10 KB each with its ML-DSA half: at a
/// head every 70 seconds, about three days of heads, well past a checkpoint's challenge window, though a hold keeps a
/// checkpoint open to a strike for as long as it lasts; at a chain point a second, each naming a new history, over an
/// hour of the stream's frames, which share their memory with a client's lines the copy leaves to memory.
const HELD: usize = 4_096;
/// How many of the places held a client's items may take, so that what a client submits cannot shorten how long the
/// stream's frames stay held, which a proof needs as a partner.
const HELD_FROM_CLIENTS: usize = HELD / 4;

/// The latest items of one kind, held in memory by signer epoch and seq, with the order they came in, oldest first, to
/// let the oldest go past `HELD`, and those held since `take_fresh` last ran.
pub(super) struct Holding<T> {
    held: BTreeMap<(u64, u64), Vec<T>>,
    order: VecDeque<(u64, u64)>,
    /// The keys of the client's items held, oldest first.
    from_clients: VecDeque<(u64, u64)>,
    /// The most client items held. It is `usize::MAX` where the places are not shared with the stream's frames.
    client_share: usize,
    fresh: BTreeSet<(u64, u64)>,
}

impl<T> Default for Holding<T> {
    fn default() -> Self {
        Self {
            held: BTreeMap::new(),
            order: VecDeque::new(),
            from_clients: VecDeque::new(),
            client_share: usize::MAX,
            fresh: BTreeSet::new(),
        }
    }
}

impl<T: Evidence> Holding<T> {
    /// Creates a holding that shares its places with another source, so that a client's items take at most
    /// `HELD_FROM_CLIENTS` of them.
    pub(super) fn shared() -> Self {
        Self { client_share: HELD_FROM_CLIENTS, ..Self::default() }
    }

    /// Holds `item` by its signer epoch and seq, unless an item held covers it, letting the oldest go past `HELD`;
    /// whether it is held now.
    pub(super) fn hold(&mut self, item: T) -> bool {
        let key = item.key();
        let at = self.held.entry(key).or_default();
        if let Some(covering) = at.iter().position(|held| held.covers(&item)) {
            // The stream's item replaces a client's that covers it, so that the client's share, not the stream's
            // places, is what a flood of public frames uses up.
            if at[covering].from_client() && !item.from_client() {
                at[covering] = item;
                if let Some(place) = self.from_clients.iter().position(|held| *held == key) {
                    self.from_clients.remove(place);
                }
            }
            return false;
        }
        let from_client = item.from_client();
        at.push(item);
        self.order.push_back(key);
        self.fresh.insert(key);
        if from_client {
            self.from_clients.push_back(key);
            // A client's items past their share let the client's oldest go, not the stream's.
            if self.from_clients.len() > self.client_share
                && let Some(oldest) = self.from_clients.pop_front()
            {
                self.let_go(oldest, true);
            }
        }
        if self.order.len() > HELD
            && let Some(oldest) = self.order.pop_front()
        {
            if self.let_go_first(oldest) == Some(true)
                && let Some(at) = self.from_clients.iter().position(|held| *held == oldest)
            {
                self.from_clients.remove(at);
            }
        }
        true
    }

    /// Lets go the oldest item at `key` that is from a client when `client` is true, or is not when it is false. It
    /// also lets go its place in the order.
    fn let_go(&mut self, key: (u64, u64), client: bool) {
        let Some(at) = self.held.get_mut(&key) else { return };
        let Some(position) = at.iter().position(|held| held.from_client() == client) else { return };
        at.remove(position);
        if at.is_empty() {
            self.held.remove(&key);
            self.fresh.remove(&key);
        }
        if let Some(place) = self.order.iter().position(|held| *held == key) {
            self.order.remove(place);
        }
    }

    /// Lets go the oldest item at `key`, whose place has left the order already. It returns whether the item was from
    /// a client, or none when no item is held at `key`.
    fn let_go_first(&mut self, key: (u64, u64)) -> Option<bool> {
        let at = self.held.get_mut(&key)?;
        let gone = at.remove(0).from_client();
        if at.is_empty() {
            self.held.remove(&key);
            // A key let go is fresh no more, so the fresh keys stay as few as the held ones however long nothing
            // takes them.
            self.fresh.remove(&key);
        }
        Some(gone)
    }

    /// Whether an item held covers `item`.
    pub(super) fn holds(&self, item: &T) -> bool {
        let (epoch, seq) = item.key();
        self.at(epoch, seq).iter().any(|held| held.covers(item))
    }

    /// The items held of signer epoch `epoch` at `seq`.
    pub(super) fn at(&self, epoch: u64, seq: u64) -> &[T] {
        self.held.get(&(epoch, seq)).map_or(&[], Vec::as_slice)
    }

    /// The signer epochs and seqs of the items held since the last call.
    pub(super) fn take_fresh(&mut self) -> BTreeSet<(u64, u64)> {
        std::mem::take(&mut self.fresh)
    }

    /// Whether as many items are held as can be and `item`'s signer epoch and seq are older than all of theirs, so that
    /// holding it would only let a newer one go.
    pub(super) fn older_than_held(&self, item: &T) -> bool {
        self.order.len() >= HELD && self.held.first_key_value().is_some_and(|(oldest, _)| item.key() < *oldest)
    }
}

/// One kind of evidence's file, and its latest items held.
pub(super) struct Kept<T> {
    file: File,
    /// The latest lines written or found, oldest first, and the same as a set.
    recent: VecDeque<String>,
    seen: BTreeSet<String>,
    /// The items that arrived and are not written yet, oldest first.
    pending: VecDeque<String>,
    /// Whether the last write failed.
    failing: bool,
    /// Whether a failed write may have left part of its line that the file could not be cut back from: the next
    /// write then starts a line of its own.
    torn: bool,
    holding: Holding<T>,
}

impl<T: Evidence> Kept<T> {
    /// Opens the kind's file in `dir`, appending to what it holds; a last line a crash left without its newline is
    /// ended first, so the next item starts a line of its own and the torn one is kept as it was. The file is read a
    /// line at a time, keeping only its last lines, so a start's memory does not grow with it.
    /// Error cases:
    /// - the directory or file cannot be created, read or opened
    pub(super) fn open(dir: &Path) -> anyhow::Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let path = dir.join(T::FILE);
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        // The last lines, as text and as the items they hold: a torn line, one too long, or one an older release wrote
        // in another form is kept in the file and held by nothing.
        let (mut recent, mut items) = (VecDeque::new(), VecDeque::new());
        let (mut reader, mut line, mut ended) = (BufReader::new(&file), Vec::new(), true);
        loop {
            let read = read_line(&mut reader, &mut line).with_context(|| format!("reading {}", path.display()))?;
            if read.consumed == 0 {
                break;
            }
            ended = read.ended;
            let Read { long: false, .. } = read else { continue };
            let Ok(text) = String::from_utf8(std::mem::take(&mut line)) else { continue };
            if let Ok(item) = serde_json::from_str::<T>(&text) {
                items.push_back(item);
                if items.len() > HELD {
                    items.pop_front();
                }
            }
            recent.push_back(text);
            if recent.len() > REMEMBERED {
                recent.pop_front();
            }
        }
        if !ended {
            file.write_all(b"\n").and_then(|()| file.sync_data()).context("ending the evidence file's last line")?;
        }
        let seen = recent.iter().cloned().collect();
        let mut kept = Self {
            file,
            recent,
            seen,
            pending: VecDeque::new(),
            failing: false,
            torn: false,
            holding: Holding::default(),
        };
        // What a start reads is fresh once, so a prover judges it again.
        for item in items {
            kept.holding.hold(item);
        }
        Ok(kept)
    }

    /// Holds `item` and queues it to be written, unless an item held covers it, then writes what is queued.
    pub(super) fn keep(&mut self, item: T) {
        let line = serde_json::to_string(&item);
        let held = self.holding.hold(item);
        match line {
            Ok(line) if held => self.pending.push_back(line),
            Ok(_) => {}
            Err(e) => warn!(alert = "watch_evidence_failed", "a {} could not be encoded: {e:#}", T::WHAT),
        }
        self.retry();
    }

    /// Whether an item held covers `item`.
    pub(super) fn holds(&self, item: &T) -> bool {
        self.holding.holds(item)
    }

    /// The items held of signer epoch `epoch` at `seq`.
    pub(super) fn at(&self, epoch: u64, seq: u64) -> &[T] {
        self.holding.at(epoch, seq)
    }

    /// The signer epochs and seqs of the items held since the last call.
    pub(super) fn take_fresh(&mut self) -> BTreeSet<(u64, u64)> {
        self.holding.take_fresh()
    }

    /// Whether as many items are held as can be and `item` is older than all of them (`Holding::older_than_held`).
    pub(super) fn older_than_held(&self, item: &T) -> bool {
        self.holding.older_than_held(item)
    }

    /// Whether items wait to be written, as while writes fail.
    pub(super) fn writing(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Writes the queued items, stopping at the first that cannot be written, which stays first in the queue.
    pub(super) fn retry(&mut self) {
        while let Some(line) = self.pending.front() {
            if self.seen.contains(line) {
                self.pending.pop_front();
                continue;
            }
            // A write that fails part way leaves a prefix of the line: the file goes back to where the write began, and
            // where it cannot, the next write starts a line of its own, so no item is ever appended to a prefix.
            let began = self.file.metadata().map(|meta| meta.len()).ok();
            let lead = if self.torn { "\n" } else { "" };
            let written =
                self.file.write_all(format!("{lead}{line}\n").as_bytes()).and_then(|()| self.file.sync_data());
            if let Err(e) = written {
                let cut_back = began.is_some_and(|began| self.file.set_len(began).is_ok());
                self.torn |= !cut_back;
                let left =
                    if cut_back { "" } else { "; the file could not be cut back, so a partial line may stay in it" };
                warn!(
                    alert = "watch_evidence_failed",
                    "a {} could not be written, and stays queued: {e}{left}",
                    T::WHAT
                );
                self.failing = true;
                return;
            }
            self.torn = false;
            let line = self.pending.pop_front().expect("the item just written");
            self.seen.insert(line.clone());
            self.recent.push_back(line);
            if self.recent.len() > REMEMBERED
                && let Some(oldest) = self.recent.pop_front()
            {
                self.seen.remove(&oldest);
            }
        }
        if std::mem::take(&mut self.failing) {
            info!(alert_resolved = "watch_evidence_failed", "the queued {}s are written", T::WHAT);
        }
    }

    /// Makes the writes to the file at `path` fail as a failing disk does: `prefix` lands first, as a write that
    /// fails part way leaves it, and the file is then open read-only, so a write and its cut-back both fail.
    #[cfg(test)]
    pub(super) fn fail_writes(&mut self, path: &Path, prefix: &str) {
        self.file.write_all(prefix.as_bytes()).unwrap();
        self.file = File::open(path).unwrap();
    }

    /// Opens the file at `path` for appending again.
    #[cfg(test)]
    pub(super) fn restore_writes(&mut self, path: &Path) {
        self.file = OpenOptions::new().append(true).open(path).unwrap();
    }

    /// How many items wait to be written.
    #[cfg(test)]
    pub(super) fn waiting(&self) -> usize {
        self.pending.len()
    }
}
