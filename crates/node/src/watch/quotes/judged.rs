//! This module stores what the watcher's judge found of each posting, for the quote check, in `judged.json`.
//!
//! The quote check challenges a quote only in a checkpoint that matches the copy at its seq, root and command prefix.
//! The judge decides which postings match (`watch::judge`). This module stores the checkpoints that match, and every
//! other posting that the judge holds. Such a posting either differs from the copy, or the judge cannot judge it yet.
//! No quote is challenged in such a posting. Any stored posting that is past its window still lets go a quote that it
//! covers.
//!
//! # How long a posting is stored
//!
//! Each posting is stored from the poll at which the judge finds it. It is stored until the store shows it past its
//! challenge window and no stored quote that it covers remains. It is also let go once a day of the agreed block's
//! time has passed, which is longer than any window that the store accepts.
//!
//! The judge's poll saves what it found before it saves its own progress. A posting whose event the progress has passed
//! is therefore never lost. The quote check's poll saves what it prunes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use alloy::primitives::B256;
use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::watch::quotes::challenge::{Checkpoints, Posting};

/// How long a posting is stored once the judge finds it, a day, in seconds of the agreed block's time. A day is longer
/// than any challenge window that the store accepts.
const KEPT_FOR: u64 = 86_400;
const FILE: &str = "judged.json";

/// What the watcher's judge found of a posting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Judgment {
    /// The copy holds the posting's root at its seq, and the fields that the store holds match the copy's. Where a gap
    /// that the copy took from the chain lacks the posting's entry, the fields match in every field that the copy can
    /// check. `prefix` is the store's command prefix for the posting.
    Agrees { prefix: B256 },
    /// The copy holds another root, or a field that the store holds differs from the copy's.
    Differs,
    /// The judge holds the posting but cannot judge it yet. The copy lacks the commands that the posting covers or has
    /// not reached it, or the store's record of it is unread. An earlier agreement still stands.
    Held,
}

/// A checkpoint as a challenge names it, by its seq, state root and command prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointId {
    pub seq: u64,
    pub root: B256,
    pub prefix: B256,
}

/// A checkpoint that the judge agreed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Agreed {
    pub id: CheckpointId,
    /// The agreed block's time, in seconds, at the poll that first took the judge's agreement.
    pub agreed_at: u64,
}

/// A posting that the judge holds but has not agreed. It differs from the copy, or the judge cannot judge it yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Unagreed {
    pub seq: u64,
    pub root: B256,
    /// The agreed block's time, in seconds, at the poll that first found the posting so.
    pub found_at: u64,
}

/// What the file holds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Kept {
    pub agreed: Vec<Agreed>,
    pub unagreed: Vec<Unagreed>,
}

/// The postings that the judge found, by seq, and the file that stores them.
pub(crate) struct Judged {
    file: PathBuf,
    agreed: BTreeMap<u64, Agreed>,
    unagreed: BTreeMap<u64, Unagreed>,
    saved: Kept,
}

impl Judged {
    /// Opens what `judged.json` in the data directory `dir` holds, or an empty store when the file does not exist.
    /// Error cases:
    /// - The file cannot be read or does not parse.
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

    /// Records what the judge found of the posting at `seq` with `root`, at a poll whose agreed block's time is `time`:
    ///
    /// - A posting that agrees is stored in place of any other at its seq, from when it was first agreed.
    /// - A posting that differs loses its agreement, and is stored as unagreed.
    /// - A posting that the judge cannot judge yet is stored as unagreed, unless it is already agreed.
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

    /// Returns whether the judge agreed the checkpoint `id`.
    pub(crate) fn agrees(&self, id: CheckpointId) -> bool {
        self.agreed.get(&id.seq).is_some_and(|agreed| agreed.id == id)
    }

    /// Returns the seqs of every posting that the judge found, agreed or not, from `seq` on, in order.
    pub(crate) fn seqs_from(&self, seq: u64) -> BTreeSet<u64> {
        let agreed = self.agreed.range(seq..).map(|(seq, _)| *seq);
        agreed.chain(self.unagreed.range(seq..).map(|(seq, _)| *seq)).collect()
    }

    /// Lets go of each posting that `checkpoints`, a poll's reads, show past its window in the store, when it covers no
    /// quote that a stored suspect names. `holds` tells whether a posting covers such a quote. Also lets go of each
    /// posting found a day or more before `time`, the agreed block's time. When `checkpoints` is `None`, only the day
    /// applies.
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

    /// Returns what is stored, in seq order.
    pub(crate) fn kept(&self) -> Kept {
        Kept { agreed: self.agreed.values().cloned().collect(), unagreed: self.unagreed.values().cloned().collect() }
    }

    /// Saves what the judge found, whole or not at all, when it differs from what the file holds.
    /// Error cases:
    /// - The file cannot be written or renamed into place.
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
