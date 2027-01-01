//! The state roots a watcher asks the replica for at seqs of its choosing: a posted checkpoint may name a command
//! the copy holds no checkpoint entry for, and the state after it is only there as the replay passes it. Each is taken
//! with the inputs digest there and its preimage, the engine's input counters.

use std::collections::{BTreeMap, BTreeSet};

use engine_core::eip712::B256;

use crate::sequencer::replay::LiveReplay;
use crate::sequencer::replay::gaps::{Counters, counters_of};

/// The state roots a watcher asks the replica for at seqs of its choosing.
#[derive(Default)]
pub(super) struct Rooted {
    pub(super) wanted: BTreeSet<u64>,
    pub(super) taken: BTreeMap<u64, B256>,
    /// The inputs digest the replica took with each root in `taken`, and its preimage.
    pub(super) taken_inputs: BTreeMap<u64, B256>,
    pub(super) taken_counters: BTreeMap<u64, Counters>,
    /// The root of the first checkpoint entry the replica verified at each seq, which it keeps for good: a posting
    /// judged long after the entry left the replica's window still finds it.
    pub(super) entries: BTreeMap<u64, B256>,
    /// The same entries, those that are v3, without their signatures: what a watcher compares the vault's stored
    /// fields with.
    pub(super) checkpoints: BTreeMap<u64, crate::log::Checkpoint>,
    /// The inputs digest after each entry's command and its preimage, both kept for good as `entries` is: a posting
    /// that lands after its seq was released is still judged on them.
    pub(super) entry_inputs: BTreeMap<u64, B256>,
    pub(super) entry_counters: BTreeMap<u64, Counters>,
    /// Each rebuilt link the log holds, by its seq and without its signatures. Like `entries`, it is never let go. The
    /// replay checked each link's signature, and its prefix where the replay still held the prefix at its seq. The
    /// replay did not check its root, as the log holds the link after the replay passed its seq.
    pub(super) links: BTreeMap<u64, crate::log::Checkpoint>,
    /// The store's interval cap, with which the replica takes the roots where the gate would rebuild a missing link
    /// (`want_link_roots`); `None` takes none.
    pub(super) link_cap: Option<u64>,
    /// Whether the replica was told the store's cap, or that the store has none.
    pub(super) cap_known: bool,
    /// The seqs of the latest checkpoint and link entries, newest last, which a rebuild's links would extend.
    pub(super) anchors: std::collections::VecDeque<u64>,
    /// The seqs one cap and more after each of `anchors`, where the replica takes the state root as it passes them.
    pub(super) link_wanted: BTreeSet<u64>,
    /// The seq of the vault's latest checkpoint as the watcher last read it. Every chain of links the vault takes
    /// starts there, so the replica takes the state at every cap after it, one cap ahead at a time, however long the
    /// chain (`anchor_posted`).
    pub(super) posted: Option<u64>,
}

impl Rooted {
    /// Takes `seq` as an anchor a rebuild's links would extend, with the replica at `tip`: the state at each of the
    /// next `LINK_ROOTS_AHEAD` caps after each of the latest anchors, and at the next cap after the vault's latest
    /// checkpoint.
    fn anchor(&mut self, seq: u64, tip: u64) {
        let Some(cap) = self.link_cap else { return };
        self.anchors.push_back(seq);
        if self.anchors.len() > LINK_ANCHORS {
            self.anchors.pop_front();
        }
        let boundaries = self.anchors.iter().flat_map(|anchor| (1..=LINK_ROOTS_AHEAD).map(move |k| anchor + k * cap));
        self.link_wanted = boundaries.filter(|boundary| *boundary > tip).collect();
        self.want_next_posted(tip);
    }

    /// Wants the first cap after the vault's latest checkpoint past `tip`.
    fn want_next_posted(&mut self, tip: u64) {
        let (Some(cap), Some(posted)) = (self.link_cap, self.posted) else { return };
        if let Some(next) = next_boundary(posted, cap, tip) {
            self.link_wanted.insert(next);
        }
    }

    /// Whether the replica takes the state after the command at `seq`, which it has just applied, for a link that may
    /// stand there. It then wants the next cap after the vault's latest checkpoint, one cap ahead at a time.
    pub(super) fn pass_link_boundary(&mut self, seq: u64) -> bool {
        let at = self.link_wanted.remove(&seq);
        if at {
            self.want_next_posted(seq);
        }
        at
    }
}

/// How many checkpoint and link entries back the replica takes roots after, as a rebuild's links extend the gate's
/// parent, which may be a main checkpoint before the fallback chain's newest link.
const LINK_ANCHORS: usize = 4;

/// How many caps after each anchor the replica takes a root at: a rebuild of that many links.
const LINK_ROOTS_AHEAD: u64 = 16;

/// Returns the first seq that is a whole number of `cap`s after `anchor` and past `tip`, at least one cap after
/// `anchor`. Returns `None` when that seq would pass `u64::MAX`.
fn next_boundary(anchor: u64, cap: u64, tip: u64) -> Option<u64> {
    let caps = tip.saturating_sub(anchor) / cap + 1;
    caps.checked_mul(cap).and_then(|ahead| anchor.checked_add(ahead))
}

impl LiveReplay {
    /// Has the replica take the state root, inputs digest and counters at each seq a rebuilt link would stand at under
    /// the store's interval `cap`: one cap and more after each of the latest checkpoint and link entries
    /// (`checkpoints::rebuild`). A link the log holds only after the commands since its seq is then judged on the state
    /// the replica took there. The entries the replay passed before it was told the cap count too, so a copy opened
    /// after the gate's parent still takes the state where a rebuild over it would stand.
    pub(crate) fn want_link_roots(&mut self, cap: Option<u64>) {
        let cap = cap.filter(|cap| *cap > 0);
        if self.rooted.cap_known && self.rooted.link_cap == cap {
            return;
        }
        (self.rooted.link_cap, self.rooted.cap_known) = (cap, true);
        self.rooted.anchors.clear();
        self.rooted.link_wanted.clear();
        self.rooted.posted = None;
        let passed: BTreeSet<u64> = self.anchor_seqs().collect();
        let latest: Vec<u64> = passed.into_iter().rev().take(LINK_ANCHORS).collect();
        for seq in latest.into_iter().rev() {
            self.anchor_link_roots(seq);
        }
    }

    /// Whether a rebuilt link may stand at `seq` under the store's cap: a whole number of caps after a checkpoint or
    /// link the replica knows of (`anchor_seqs`), or, over the log's start, one command short of a whole number of caps
    /// (`LinkPlan::first`). It is true of any seq while the replica has not been told the cap. It is false of every seq
    /// under a store with no cap, where the gate rebuilds no link.
    pub(crate) fn may_hold_link(&self, seq: u64) -> bool {
        if !self.rooted.cap_known {
            return true;
        }
        let Some(cap) = self.rooted.link_cap else { return false };
        let after = |anchor: u64| seq > anchor && (seq - anchor).is_multiple_of(cap);
        (seq + 1).is_multiple_of(cap) || self.anchor_seqs().any(after)
    }

    /// The seqs of the checkpoints a rebuild's links may extend: each checkpoint and link entry the replica verified,
    /// each checkpoint before the daily snapshot it went on from, as the snapshot carries their roots, and the vault's
    /// latest checkpoint as the watcher last read it.
    fn anchor_seqs(&self) -> impl Iterator<Item = u64> + '_ {
        let entries = self.rooted.entries.keys().chain(self.rooted.links.keys());
        entries.chain(self.replay.payout_checkpoints.keys()).copied().chain(self.rooted.posted)
    }

    /// Takes `seq`, the vault's latest checkpoint as the watcher read it, as the start of every chain of links the
    /// vault can take next. The replica takes the state at the first cap after it that it has not passed, and at each
    /// cap after that one as it passes it (`Rooted::pass_link_boundary`). A copy that passed a cap after `seq` before
    /// the watcher read `seq` took no state there, and a link at it is judged by a replay of the copy (`watch::links`).
    pub(crate) fn anchor_posted(&mut self, seq: u64) {
        if self.rooted.link_cap.is_none() || self.rooted.posted == Some(seq) {
            return;
        }
        self.rooted.posted = Some(seq);
        let tip = self.replay.engine.last_seq().unwrap_or(0);
        self.rooted.want_next_posted(tip);
    }

    /// Takes `seq`, a checkpoint or link entry's seq, as an anchor a rebuild's links would extend.
    pub(super) fn anchor_link_roots(&mut self, seq: u64) {
        let tip = self.replay.engine.last_seq().unwrap_or(0);
        self.rooted.anchor(seq, tip);
    }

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

    /// Records the root of `checkpoint`, an entry the replay has verified against its own state, and the inputs digest
    /// there.
    pub(super) fn record_entry_root(&mut self, checkpoint: &crate::log::Checkpoint) {
        if let Ok(root) = checkpoint.root.parse() {
            self.rooted.entries.entry(checkpoint.seq).or_insert(root);
            let inputs = self.replay.engine.inputs_digest();
            self.rooted.entry_inputs.entry(checkpoint.seq).or_insert(inputs);
            let counters = counters_of(&self.replay.engine);
            self.rooted.entry_counters.entry(checkpoint.seq).or_insert(counters);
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

    /// Lets go of what was kept for `seq`: its link, checkpoint and taken root, once its posting has settled. A
    /// checkpoint entry's root, inputs digest and input counters stay.
    pub(crate) fn release(&mut self, seq: u64) {
        self.retained.keeping.remove(&seq);
        self.retained.kept.remove(&seq);
        self.retained.kept_checkpoints.remove(&seq);
        self.rooted.wanted.remove(&seq);
        self.rooted.taken.remove(&seq);
        self.rooted.taken_inputs.remove(&seq);
        self.rooted.taken_counters.remove(&seq);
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

    /// The inputs digest after the command at `seq`, where `root_at` gives a root: as the replica held it at a
    /// checkpoint entry of the copy, took it with its root (`want_root`), or took it where a gap's edge proved a
    /// checkpoint entry the copy lacks stood (`Replay::proved`), which it keeps for good as it does an entry's.
    pub(crate) fn inputs_at(&self, seq: u64) -> Option<B256> {
        let entry = self.rooted.entry_inputs.get(&seq).copied();
        let taken = entry.or_else(|| self.rooted.taken_inputs.get(&seq).copied());
        taken.or_else(|| self.replay.proved(seq).map(|proved| proved.inputs))
    }

    /// The input counters after the command at `seq`, the preimage of `inputs_at`'s digest, where the replica holds them.
    pub(crate) fn counters_at(&self, seq: u64) -> Option<Counters> {
        let entry = self.rooted.entry_counters.get(&seq).copied();
        let taken = entry.or_else(|| self.rooted.taken_counters.get(&seq).copied());
        taken.or_else(|| self.replay.proved(seq).map(|proved| proved.counters))
    }

    /// The rebuilt link the log holds at `seq`, without its signatures (`LogEntry::Link`).
    pub(crate) fn rebuilt_link(&self, seq: u64) -> Option<&crate::log::Checkpoint> {
        self.rooted.links.get(&seq)
    }

    /// The first v3 checkpoint entry the replica verified at `seq`, without its signatures.
    pub(crate) fn verified_checkpoint(&self, seq: u64) -> Option<&crate::log::Checkpoint> {
        self.rooted.checkpoints.get(&seq)
    }

    /// Drops the root taken at `seq`, once judged.
    pub(crate) fn forget_root(&mut self, seq: u64) {
        self.rooted.taken.remove(&seq);
        self.rooted.taken_inputs.remove(&seq);
        self.rooted.taken_counters.remove(&seq);
        self.rooted.wanted.remove(&seq);
    }

    /// The state root as the entries applied so far leave it, committed beside the tree's versions with none released,
    /// so the last checkpoint's version stays for the root worker to release (`roots::root_beside_kept`).
    pub(crate) fn tip_root(&mut self) -> B256 {
        crate::sequencer::roots::root_beside_kept(&mut self.replay.engine)
    }

    /// Takes the state root as the entries applied so far leave it, as the command at `seq`'s, beside the last
    /// checkpoint's version (`tip_root`), with the inputs digest there.
    pub(super) fn take_root(&mut self, seq: u64) {
        let root = self.tip_root();
        self.rooted.taken.insert(seq, root);
        self.rooted.taken_inputs.insert(seq, self.replay.engine.inputs_digest());
        self.rooted.taken_counters.insert(seq, counters_of(&self.replay.engine));
    }
}

#[cfg(test)]
mod tests {
    use super::{Rooted, next_boundary};

    /// The replica wants the state at every cap after the vault's latest checkpoint as it passes each one, however
    /// many caps on, with no entry to anchor them. Entries between them, at other caps, leave the chain in place.
    #[test]
    fn the_replica_wants_every_cap_after_the_vaults_latest_checkpoint() {
        for entries in [false, true] {
            let mut rooted = Rooted { link_cap: Some(10), posted: Some(100), ..Default::default() };
            rooted.want_next_posted(100);
            let mut taken = Vec::new();
            for seq in 101..=400 {
                if entries && seq % 10 == 3 {
                    rooted.anchor(seq, seq);
                }
                if rooted.pass_link_boundary(seq) {
                    taken.push(seq);
                }
            }
            let posted: Vec<u64> = (1..=30).map(|k| 100 + 10 * k).collect();
            let at_posted: Vec<u64> = taken.into_iter().filter(|seq| seq % 10 == 0).collect();
            assert_eq!(at_posted, posted, "with entries: {entries}");
        }
    }

    /// The next boundary after the vault's latest checkpoint is one cap after it until the tip passes that, and then
    /// the first whole number of caps past the tip, however many caps on.
    #[test]
    fn the_next_boundary_is_the_first_whole_cap_past_the_tip() {
        assert_eq!(next_boundary(100, 10, 50), Some(110), "a tip before the checkpoint");
        assert_eq!(next_boundary(100, 10, 105), Some(110));
        assert_eq!(next_boundary(100, 10, 110), Some(120), "a tip at a boundary wants the next");
        assert_eq!(next_boundary(100, 10, 100 + 10 * 1000 + 3), Some(100 + 10 * 1001), "a thousand caps on");
        assert_eq!(next_boundary(u64::MAX - 5, 10, u64::MAX - 1), None);
    }
}
