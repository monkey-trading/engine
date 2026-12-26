//! The signed log heads the watcher holds, kept as it saw them: those the operator's stream carried and those it read
//! from `LogHeads`' posts. A proof that two signed artefacts conflict needs both. One line of JSON each, written whole
//! and synced, in the order they arrived; a head already in the file's last lines, whole, is not written again, and
//! two heads that differ in any field are both kept. A head that could not be written stays queued and is written at
//! the next attempt, with Warning `watch_evidence_failed` until it is. The latest heads are held in memory by signer
//! epoch and seq, those of the file's last lines from a start, for a proof to find, and each is fresh once.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;

use anyhow::Context;
use tracing::{info, warn};

use crate::log_heads::SignedHead;

const FILE: &str = "heads.jsonl";
/// How many of the latest lines are remembered to keep a head from being written twice.
const REMEMBERED: usize = 4096;
/// How many of the latest heads are held by signer epoch and seq: at a head every 70 seconds, about three days of them,
/// past the challenge window of every checkpoint a proof could still strike, at about 5 KB each with its ML-DSA half.
const HELD: usize = 4_096;

/// The heads file.
pub(super) struct Heads {
    file: File,
    /// The latest lines written or found, oldest first, and the same as a set.
    recent: VecDeque<String>,
    seen: BTreeSet<String>,
    /// The heads that arrived and are not written yet, oldest first.
    pending: VecDeque<String>,
    /// Whether the last write failed.
    failing: bool,
    /// Whether a failed write may have left part of its line that the file could not be cut back from: the next
    /// write then starts a line of its own.
    torn: bool,
    /// The latest heads by signer epoch and seq, and the order they came in, oldest first, to let the oldest go.
    held: BTreeMap<(u64, u64), Vec<SignedHead>>,
    order: VecDeque<(u64, u64)>,
    /// The signer epochs and seqs of the heads held since `take_fresh` last ran.
    fresh: BTreeSet<(u64, u64)>,
}

impl Heads {
    /// Opens the heads file in `dir`, appending to what it holds; a last line a crash left without its newline is
    /// ended first, so the next head starts a line of its own and the torn one is kept as it was.
    /// Error cases:
    /// - the directory or file cannot be created, read or opened
    pub(super) fn open(dir: &Path) -> anyhow::Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let path = dir.join(FILE);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let skip = text.lines().count().saturating_sub(REMEMBERED);
        let recent: VecDeque<String> = text.lines().skip(skip).map(str::to_owned).collect();
        let seen = recent.iter().cloned().collect();
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        if !text.is_empty() && !text.ends_with('\n') {
            file.write_all(b"\n").and_then(|()| file.sync_data()).context("ending the heads file's last line")?;
        }
        let mut heads = Self {
            file,
            recent,
            seen,
            pending: VecDeque::new(),
            failing: false,
            torn: false,
            held: BTreeMap::new(),
            order: VecDeque::new(),
            fresh: BTreeSet::new(),
        };
        // A torn line, or one an older release wrote in another form, is kept in the file and held by nothing.
        let skip = text.lines().count().saturating_sub(HELD);
        // What a start reads is fresh once, so a prover judges it again.
        for head in text.lines().skip(skip).filter_map(|line| serde_json::from_str::<SignedHead>(line).ok()) {
            heads.hold(head);
        }
        Ok(heads)
    }

    /// Queues `head`, holds it, and writes what is queued.
    pub(super) fn keep(&mut self, head: SignedHead) {
        match serde_json::to_string(&head) {
            Ok(line) => self.pending.push_back(line),
            Err(e) => warn!(alert = "watch_evidence_failed", "a signed head could not be encoded: {e:#}"),
        }
        self.hold(head);
        self.retry();
    }

    /// The heads held of signer epoch `epoch` at `seq`.
    pub(super) fn at(&self, epoch: u64, seq: u64) -> &[SignedHead] {
        self.held.get(&(epoch, seq)).map_or(&[], Vec::as_slice)
    }

    /// The signer epochs and seqs of the heads held since the last call.
    pub(super) fn take_fresh(&mut self) -> BTreeSet<(u64, u64)> {
        std::mem::take(&mut self.fresh)
    }

    /// Holds `head` by its signer epoch and seq, unless the same head is held, letting the oldest go past `HELD`.
    fn hold(&mut self, head: SignedHead) {
        let key = (head.epoch, head.head.head.seq);
        let at = self.held.entry(key).or_default();
        if at.contains(&head) {
            return;
        }
        at.push(head);
        self.order.push_back(key);
        self.fresh.insert(key);
        if self.order.len() > HELD
            && let Some(oldest) = self.order.pop_front()
            && let Some(at) = self.held.get_mut(&oldest)
        {
            at.remove(0);
            if at.is_empty() {
                self.held.remove(&oldest);
            }
        }
    }

    /// Writes the queued heads, stopping at the first that cannot be written, which stays first in the queue.
    pub(super) fn retry(&mut self) {
        while let Some(line) = self.pending.front() {
            if self.seen.contains(line) {
                self.pending.pop_front();
                continue;
            }
            // A write that fails part way leaves a prefix of the line: the file goes back to where the write began, and
            // where it cannot, the next write starts a line of its own, so no head is ever appended to a prefix.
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
                    "a signed head could not be written, and stays queued: {e}{left}"
                );
                self.failing = true;
                return;
            }
            self.torn = false;
            let line = self.pending.pop_front().expect("the head just written");
            self.seen.insert(line.clone());
            self.recent.push_back(line);
            if self.recent.len() > REMEMBERED
                && let Some(oldest) = self.recent.pop_front()
            {
                self.seen.remove(&oldest);
            }
        }
        if std::mem::take(&mut self.failing) {
            info!(alert_resolved = "watch_evidence_failed", "the queued signed heads are written");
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

    /// How many heads wait to be written.
    #[cfg(test)]
    pub(super) fn waiting(&self) -> usize {
        self.pending.len()
    }
}
