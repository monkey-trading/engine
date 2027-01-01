//! The copy, the operator's log and the posting the link-field tests judge.

use std::path::{Path, PathBuf};

use alloy::primitives::{Address, B256};

use super::copy::{checkpoints, signer};
use super::links::operator_and_copy;
use super::poll::{Scripted, block, posted, watcher};
use crate::checkpoints::store::StoredCheckpoint;
use crate::custody::Observed;
use crate::log::{CheckpointV3, Offset, offset_of};
use crate::test_support::log_entries;
use crate::watch::{WatchConfig, Watcher};

/// The operator's log, a copy of it cut after its first checkpoint entry, and the seq a link stands at: a whole `cap`
/// after that entry, where no checkpoint entry of the log stands.
pub(super) struct Setup {
    pub operator: PathBuf,
    pub copy: PathBuf,
    pub first: (u64, B256),
    pub cap: u64,
    pub seq: u64,
}

impl Setup {
    /// A setup over `count` ticks of the operator's log.
    pub(super) async fn new(label: &str, count: usize) -> Self {
        let (operator, copy, first) = operator_and_copy(label, count).await;
        let held: Vec<u64> = checkpoints(&operator).iter().map(|(seq, _)| *seq).collect();
        let cap = (1..).find(|cap| !held.contains(&(first.0 + cap))).unwrap();
        Self { operator, copy, first, cap, seq: first.0 + cap }
    }

    /// The vault's view, its latest checkpoint the one posted at the link's seq with `root`.
    pub(super) fn observed(&self, root: B256) -> Observed {
        Observed {
            at: block(20),
            time: 0,
            signer: signer(),
            epoch: 1,
            latest: Some((self.seq, root)),
            head: None,
            finalized: Some(block(20)),
        }
    }

    /// A watcher over the copy whose chain posts `root` at the link's seq, and whose replica is told the store's cap.
    pub(super) fn watcher<'a>(&self, cfg: &'a WatchConfig, root: B256) -> Watcher<'a, Scripted> {
        let chain = Scripted {
            observed: self.observed(root),
            verdict: None,
            asked: Default::default(),
            events: vec![posted(self.seq, root, 5)],
        };
        let mut watcher = watcher(cfg, &self.copy, chain, 0);
        watcher.link_cap = Some(Some(self.cap));
        watcher
    }
}

/// What the store keeps of the checkpoint `signed` at `root`, as the link signed it.
pub(super) fn record_of(root: B256, signed: &CheckpointV3) -> StoredCheckpoint {
    StoredCheckpoint {
        root: root.0.into(),
        prefix: signed.prefix.0.into(),
        inputs: signed.inputs.0.into(),
        stamp: signed.stamp,
        signer: Address::from(signer().0),
        epoch: signed.epoch,
        ..StoredCheckpoint::absent()
    }
}

/// The JSON lines of the operator's log in `dir` after the command at `after`, through the command at `through`.
pub(super) fn segment(dir: &Path, after: u64, through: u64) -> Vec<u8> {
    let mut previous = None;
    let mut bytes = Vec::new();
    for entry in log_entries(dir) {
        let offset = offset_of(previous, &entry).unwrap();
        previous = Some(offset);
        if offset > Offset::start_of(after) && offset.seq <= through {
            bytes.extend(serde_json::to_vec(&entry).unwrap());
            bytes.push(b'\n');
        }
    }
    bytes
}
