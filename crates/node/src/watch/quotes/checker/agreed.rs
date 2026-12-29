//! The checkpoints a suspect may be covered and challenged in: those the watcher's judge found to match its copy, at
//! their root and in every field the store keeps. Each is kept, in `quotes.json`, from the poll that takes the judge's
//! finding until the store shows it past its challenge window or a day of the agreed block's time has passed, which is
//! longer than any window the store takes, so a posting that leaves the judge's scan before its suspect is found still
//! covers it. One the judge finds to differ later is let go.

use std::collections::BTreeMap;

use alloy::primitives::B256;
use serde::{Deserialize, Serialize};

use crate::watch::quotes::challenge::Checkpoints;

/// How long a checkpoint is kept once the judge agrees it, in seconds of the agreed block's time.
const KEPT_FOR: u64 = 86_400;

/// What the watcher's judge found of a posting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Judgment {
    /// The copy holds its root at its seq, and every field the store keeps matches the copy's.
    Agrees,
    /// The copy holds another root, or a field the store keeps differs or is unauthenticated.
    Differs,
}

/// A checkpoint the judge agreed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Agreed {
    pub seq: u64,
    pub root: B256,
    /// The agreed block's time, in seconds, at the poll that first took the judge's agreement.
    pub agreed_at: u64,
}

/// The checkpoints the judge agreed, by seq.
#[derive(Default)]
pub(crate) struct Agreements(BTreeMap<u64, Agreed>);

impl Agreements {
    /// What `kept` holds.
    pub(crate) fn of(kept: &[Agreed]) -> Self {
        Self(kept.iter().map(|agreed| (agreed.seq, agreed.clone())).collect())
    }

    /// What is kept, in seq order.
    pub(crate) fn kept(&self) -> Vec<Agreed> {
        self.0.values().cloned().collect()
    }

    /// Takes what the judge found of each posting of `judged` at a poll whose agreed block's time is `time`: a posting
    /// agreed is kept, from when it was first agreed, in place of another root at its seq; one that differs is let go.
    pub(crate) fn take(&mut self, judged: &BTreeMap<(u64, B256), Judgment>, time: u64) {
        for (&(seq, root), judgment) in judged {
            let held = self.0.get(&seq).is_some_and(|agreed| agreed.root == root);
            match judgment {
                Judgment::Agrees if !held => {
                    self.0.insert(seq, Agreed { seq, root, agreed_at: time });
                }
                Judgment::Differs if held => {
                    self.0.remove(&seq);
                }
                Judgment::Agrees | Judgment::Differs => {}
            }
        }
    }

    /// The agreed checkpoints at or after `seq`, each its seq and root, in seq order.
    pub(crate) fn from(&self, seq: u64) -> impl Iterator<Item = (u64, B256)> + '_ {
        self.0.range(seq..).map(|(seq, agreed)| (*seq, agreed.root))
    }

    /// Lets go of each checkpoint `checkpoints`, a poll's reads, show past its window, and of each agreed a day
    /// before `time`, the agreed block's time.
    pub(crate) fn prune(&mut self, checkpoints: Option<&Checkpoints>, time: u64) {
        self.0.retain(|seq, agreed| {
            time.saturating_sub(agreed.agreed_at) < KEPT_FOR
                && !checkpoints.is_some_and(|read| read.shown_settled(*seq, agreed.root))
        });
    }
}
