//! The state roots a watcher asks the replica for at seqs of its choosing: a posted checkpoint may name a command
//! the copy holds no checkpoint entry for, and the state after it is only there as the replay passes it.

use std::collections::{BTreeMap, BTreeSet};

use engine_core::eip712::B256;

use crate::sequencer::replay::LiveReplay;

/// The state roots a watcher asks the replica for at seqs of its choosing.
#[derive(Default)]
pub(super) struct Rooted {
    pub(super) wanted: BTreeSet<u64>,
    pub(super) taken: BTreeMap<u64, B256>,
    /// The root of the first checkpoint entry the replica verified at each seq, which it keeps for good: a posting
    /// judged long after the entry left the replica's window still finds it.
    pub(super) entries: BTreeMap<u64, B256>,
    /// The same entries, those that are v3, without their signatures: what a watcher compares the vault's stored
    /// fields with.
    pub(super) checkpoints: BTreeMap<u64, crate::log::Checkpoint>,
}

impl LiveReplay {
    /// Has the replica take the state root after the command at `seq` as it passes it, for a posted checkpoint
    /// the copy may hold no entry for. A seq the replica is at takes it now. `false` for one it has passed, whose
    /// state is gone unless a checkpoint entry at `seq` holds its root (`root_at`).
    pub(crate) fn want_root(&mut self, seq: u64) -> bool {
        match self.last_seq() {
            Some(last) if last == seq => {
                self.take_root(seq);
                true
            }
            Some(last) if last > seq => false,
            _ => {
                self.rooted.wanted.insert(seq);
                true
            }
        }
    }

    /// Keeps the link and checkpoint at `seq` (`keep`) and takes the state root after its command as the replica
    /// passes it, for a seq a posting names whose checkpoint entry the copy may not hold.
    pub(crate) fn keep_rooted(&mut self, seq: u64) {
        self.keep(seq);
        self.rooted.wanted.insert(seq);
    }

    /// Records the root of `checkpoint`, an entry the replay has verified against its own state.
    pub(super) fn record_entry_root(&mut self, checkpoint: &crate::log::Checkpoint) {
        if let Ok(root) = checkpoint.root.parse() {
            self.rooted.entries.entry(checkpoint.seq).or_insert(root);
            if checkpoint.v3.is_some() {
                let unsigned =
                    crate::log::Checkpoint { signature: String::new(), pq_signature: None, ..checkpoint.clone() };
                self.rooted.checkpoints.entry(checkpoint.seq).or_insert(unsigned);
            }
        }
    }

    /// Keeps the command link the replica retains at `seq` now, past the window that would drop it, for a head judged
    /// again after the replica has gone far past it.
    pub(crate) fn keep_link_present(&mut self, seq: u64) {
        if let Some(link) = self.retained.link_at(seq) {
            self.retained.kept.entry(seq).or_insert(link);
        }
    }

    /// Lets go of what was kept for `seq`: its link, checkpoint and root, once its posting has settled.
    pub(crate) fn release(&mut self, seq: u64) {
        self.retained.keeping.remove(&seq);
        self.retained.kept.remove(&seq);
        self.retained.kept_checkpoints.remove(&seq);
        self.rooted.wanted.remove(&seq);
        self.rooted.taken.remove(&seq);
    }

    /// The root `want_root` or `keep_rooted` took at `seq`, never a checkpoint entry's.
    #[cfg(test)]
    pub(crate) fn taken_root(&self, seq: u64) -> Option<B256> {
        self.rooted.taken.get(&seq).copied()
    }

    /// The state root after the command at `seq`: the root a checkpoint entry of the copy holds there, whose
    /// replay checked it, the one `want_root` took, or the one a gap's edge proved a checkpoint entry the copy lacks
    /// stood at (`Replay::proved_checkpoint`).
    pub(crate) fn root_at(&self, seq: u64) -> Option<B256> {
        let entry = self.rooted.entries.get(&seq).copied();
        let taken = entry.or_else(|| self.rooted.taken.get(&seq).copied());
        taken.or_else(|| self.replay.proved_checkpoint(seq))
    }

    /// The first v3 checkpoint entry the replica verified at `seq`, without its signatures.
    pub(crate) fn verified_checkpoint(&self, seq: u64) -> Option<&crate::log::Checkpoint> {
        self.rooted.checkpoints.get(&seq)
    }

    /// Drops the root taken at `seq`, once judged.
    pub(crate) fn forget_root(&mut self, seq: u64) {
        self.rooted.taken.remove(&seq);
        self.rooted.wanted.remove(&seq);
    }

    /// The state root as the entries applied so far leave it, committed beside the tree's versions with none released,
    /// so the last checkpoint's version stays for the root worker to release (`roots::root_beside_kept`).
    pub(crate) fn tip_root(&mut self) -> B256 {
        crate::sequencer::roots::root_beside_kept(&mut self.replay.engine)
    }

    /// Takes the state root as the entries applied so far leave it, as the command at `seq`'s, beside the last
    /// checkpoint's version (`tip_root`).
    pub(super) fn take_root(&mut self, seq: u64) {
        let root = self.tip_root();
        self.rooted.taken.insert(seq, root);
    }
}
