//! What the watcher's judge found of each posting, kept for the quote check in `judged.json`: the checkpoints that match
//! the copy, at their seq, root and command prefix, in which alone a quote is challenged, and every other posting the
//! judge holds, one that differs or one it cannot judge yet, in which none is, though one past its window still lets a
//! quote it holds go. Each is kept from the poll the judge finds it until the store shows it past its challenge window
//! and no kept quote it holds remains, or a day of the agreed block's time has passed, which is longer than any window
//! the store takes. The judge's poll saves what it found before it saves its own progress, so a posting whose event the
//! progress has passed is never lost, and the quote check's poll saves what it prunes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use alloy::primitives::B256;
use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::watch::quotes::challenge::{Checkpoints, Posting};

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
    /// The judge holds the posting but cannot judge it yet: the copy lacks the commands it covers or has not reached
    /// it, or the store's record of it is unread. An agreement stands.
    Held,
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

/// A posting the judge holds but has not agreed: it differs from the copy, or the judge cannot judge it yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Unagreed {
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
    pub unagreed: Vec<Unagreed>,
}

/// The checkpoints the judge found, by seq, and the file they are kept in.
pub(crate) struct Judged {
    file: PathBuf,
    agreed: BTreeMap<u64, Agreed>,
    unagreed: BTreeMap<u64, Unagreed>,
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
        let unagreed = saved.unagreed.iter().map(|unagreed| (unagreed.seq, unagreed.clone())).collect();
        Ok(Self { file, agreed, unagreed, saved })
    }

    /// Takes what the judge found of the posting at `seq` with `root`, at a poll whose agreed block's time is `time`:
    /// one agreed is kept, from when it was first agreed, in place of another at its seq; one that differs is no longer
    /// agreed, and is kept as unagreed; and one the judge cannot judge yet is kept as unagreed unless it is agreed.
    pub(crate) fn note(&mut self, (seq, root): (u64, B256), judgment: Judgment, time: u64) {
        let agreed = self.agreed.get(&seq).is_some_and(|agreed| agreed.id.root == root);
        match judgment {
            Judgment::Agrees { prefix } => {
                let id = CheckpointId { seq, root, prefix };
                if self.agreed.get(&seq).is_none_or(|agreed| agreed.id != id) {
                    self.agreed.insert(seq, Agreed { id, agreed_at: time });
                }
                self.unagreed.remove(&seq);
                return;
            }
            Judgment::Differs if agreed => {
                self.agreed.remove(&seq);
            }
            Judgment::Held if agreed => return,
            Judgment::Differs | Judgment::Held => {}
        }
        if self.unagreed.get(&seq).is_none_or(|unagreed| unagreed.root != root) {
            self.unagreed.insert(seq, Unagreed { seq, root, found_at: time });
        }
    }

    /// Whether the judge agreed the checkpoint `id`.
    pub(crate) fn agrees(&self, id: CheckpointId) -> bool {
        self.agreed.get(&id.seq).is_some_and(|agreed| agreed.id == id)
    }

    /// The seqs of every posting the judge found, agreed or not, from `seq` on, in order.
    pub(crate) fn seqs_from(&self, seq: u64) -> BTreeSet<u64> {
        let agreed = self.agreed.range(seq..).map(|(seq, _)| *seq);
        agreed.chain(self.unagreed.range(seq..).map(|(seq, _)| *seq)).collect()
    }

    /// Lets go of each checkpoint `checkpoints`, a poll's reads, show the store holding past its window that holds no
    /// quote a kept suspect names, as `holds` tells, and of each found a day before `time`, the agreed block's time.
    pub(crate) fn prune(&mut self, checkpoints: Option<&Checkpoints>, time: u64, holds: impl Fn(&Posting) -> bool) {
        let settled = |seq: u64, root: B256| {
            let shown = checkpoints.and_then(|read| read.shown(seq));
            shown.is_some_and(|held| held.root == root && held.settled && !holds(&held))
        };
        self.agreed
            .retain(|seq, agreed| time.saturating_sub(agreed.agreed_at) < KEPT_FOR && !settled(*seq, agreed.id.root));
        self.unagreed
            .retain(|seq, unagreed| time.saturating_sub(unagreed.found_at) < KEPT_FOR && !settled(*seq, unagreed.root));
    }

    /// What is kept, in seq order.
    pub(crate) fn kept(&self) -> Kept {
        Kept { agreed: self.agreed.values().cloned().collect(), unagreed: self.unagreed.values().cloned().collect() }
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
