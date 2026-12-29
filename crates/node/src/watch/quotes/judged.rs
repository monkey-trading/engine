//! What the watcher's judge found of each posting, kept for the quote check in `judged.json`: the checkpoints that match
//! the copy, at their seq, root and command prefix, in which alone a quote is challenged, and those that differ, in
//! which none is, though one past its window still lets a quote it holds go. Each is kept from the poll the judge finds
//! it until the store shows it past its challenge window or a day of the agreed block's time has passed, which is
//! longer than any window the store takes. The judge's poll saves what it found before it saves its own progress, so a
//! posting whose event the progress has passed is never lost, and the quote check's poll saves what it prunes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use alloy::primitives::B256;
use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::watch::quotes::challenge::Checkpoints;

/// How long a checkpoint is kept once the judge finds it, in seconds of the agreed block's time.
const KEPT_FOR: u64 = 86_400;
const FILE: &str = "judged.json";

/// What the watcher's judge found of a posting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Judgment {
    /// The copy holds its root at its seq, and the fields the store keeps match the copy's, or match it in every field
    /// the copy can check where a gap the copy took from chain lacks its entry: the store's command prefix for it.
    Agrees { prefix: B256 },
    /// The copy holds another root, or a field the store keeps differs from the copy's.
    Differs,
}

/// A checkpoint as a challenge names it: its seq, state root and command prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointId {
    pub seq: u64,
    pub root: B256,
    pub prefix: B256,
}

/// A checkpoint the judge agreed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Agreed {
    pub id: CheckpointId,
    /// The agreed block's time, in seconds, at the poll that first took the judge's agreement.
    pub agreed_at: u64,
}

/// A checkpoint the judge found to differ from the copy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Differing {
    pub seq: u64,
    pub root: B256,
    /// The agreed block's time, in seconds, at the poll that first found it so.
    pub found_at: u64,
}

/// What the file holds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Kept {
    pub agreed: Vec<Agreed>,
    pub differing: Vec<Differing>,
}

/// The checkpoints the judge found, by seq, and the file they are kept in.
pub(crate) struct Judged {
    file: PathBuf,
    agreed: BTreeMap<u64, Agreed>,
    differing: BTreeMap<u64, Differing>,
    saved: Kept,
}

impl Judged {
    /// What `judged.json` in the data directory `dir` holds, or nothing.
    /// Error cases:
    /// - the file cannot be read or does not parse
    pub(crate) fn open(dir: &Path) -> anyhow::Result<Self> {
        let file = dir.join(FILE);
        let saved: Kept = match std::fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", file.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Kept::default(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
        };
        let agreed = saved.agreed.iter().map(|agreed| (agreed.id.seq, agreed.clone())).collect();
        let differing = saved.differing.iter().map(|differing| (differing.seq, differing.clone())).collect();
        Ok(Self { file, agreed, differing, saved })
    }

    /// Takes what the judge found of the posting at `seq` with `root`, at a poll whose agreed block's time is `time`:
    /// one agreed is kept, from when it was first agreed, in place of another at its seq; one that differs is no longer
    /// agreed, and is kept as differing.
    pub(crate) fn note(&mut self, (seq, root): (u64, B256), judgment: Judgment, time: u64) {
        match judgment {
            Judgment::Agrees { prefix } => {
                let id = CheckpointId { seq, root, prefix };
                if self.agreed.get(&seq).is_none_or(|agreed| agreed.id != id) {
                    self.agreed.insert(seq, Agreed { id, agreed_at: time });
                }
                self.differing.remove(&seq);
            }
            Judgment::Differs => {
                if self.agreed.get(&seq).is_some_and(|agreed| agreed.id.root == root) {
                    self.agreed.remove(&seq);
                }
                if self.differing.get(&seq).is_none_or(|differing| differing.root != root) {
                    self.differing.insert(seq, Differing { seq, root, found_at: time });
                }
            }
        }
    }

    /// Whether the judge agreed the checkpoint `id`.
    pub(crate) fn agrees(&self, id: CheckpointId) -> bool {
        self.agreed.get(&id.seq).is_some_and(|agreed| agreed.id == id)
    }

    /// The seqs of every checkpoint the judge found, agreed or differing, from `seq` on, in order.
    pub(crate) fn seqs_from(&self, seq: u64) -> impl Iterator<Item = u64> {
        let agreed = self.agreed.range(seq..).map(|(seq, _)| *seq);
        let differing = self.differing.range(seq..).map(|(seq, _)| *seq);
        agreed.chain(differing).collect::<BTreeSet<u64>>().into_iter()
    }

    /// Lets go of each checkpoint `checkpoints`, a poll's reads, show the store holding past its window, and of each
    /// found a day before `time`, the agreed block's time.
    pub(crate) fn prune(&mut self, checkpoints: Option<&Checkpoints>, time: u64) {
        let settled = |seq: u64, root: B256| {
            checkpoints.and_then(|read| read.shown(seq)).is_some_and(|held| held.root == root && held.settled)
        };
        self.agreed
            .retain(|seq, agreed| time.saturating_sub(agreed.agreed_at) < KEPT_FOR && !settled(*seq, agreed.id.root));
        self.differing.retain(|seq, differing| {
            time.saturating_sub(differing.found_at) < KEPT_FOR && !settled(*seq, differing.root)
        });
    }

    /// What is kept, in seq order.
    pub(crate) fn kept(&self) -> Kept {
        Kept { agreed: self.agreed.values().cloned().collect(), differing: self.differing.values().cloned().collect() }
    }

    /// Keeps what the judge found when it differs from what the file holds, whole or not at all.
    /// Error cases:
    /// - the file cannot be written or renamed into place
    pub(crate) fn save(&mut self) -> anyhow::Result<()> {
        let kept = self.kept();
        if kept == self.saved {
            return Ok(());
        }
        crate::watch::quotes::state::write_whole(&self.file, &serde_json::to_vec(&kept)?)?;
        self.saved = kept;
        Ok(())
    }
}
