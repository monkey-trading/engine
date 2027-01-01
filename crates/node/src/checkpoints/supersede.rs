//! The checkpoint worker's side of a checkpoint the vault refuses for good: its reservation already marks it
//! superseded (`rpc::submission::supersede`), so the worker drops it and every checkpoint signed over it, raises
//! `checkpoint_superseded` and tells the sequencer, which signs the next over its parent or moves onto the fallback
//! chain (`sequencer::checkpoints::chains`). Once a checkpoint is final, the checkpoints no chain from it reaches are
//! dropped the same way: the vault can never take them.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use tokio::sync::mpsc;
use tracing::warn;

use crate::checkpoints::{CheckpointChain, Poster, View, Work};
use crate::log::{Checkpoint, CheckpointParent};
use crate::sequencer::Request;

/// The checkpoints the vault can never take, by seq and root, each with the signer epoch it was signed in. A checkpoint
/// is dead when it was superseded, signed over a dead one, or left off the chains from a final checkpoint. Work over a
/// dead one is dropped as it arrives, as the sequencer may sign over one before it hears of it.
///
/// A rebuilt link may have the seq and root of a dead checkpoint and still be one the vault takes. It may be the same
/// link signed again in a later epoch, after the one superseded for its past epoch. It may also stand over another
/// parent, as a link rebuilt over a fallback chain at the seq of a dead main checkpoint. The set records such a
/// checkpoint as live at that seq and root (`revived`), with its epoch and parent.
///
/// A parent names only a seq and root. So a checkpoint over a dead one's seq and root is dead, unless a live one was
/// recorded there in the child's epoch or an earlier one. The set keeps the parents of each checkpoint it marked dead
/// for itself, as superseded, or as the first of a branch off the chains. A checkpoint it marked dead only for its
/// parent is dead again only while that parent is. A link rebuilt over a revived parent may share that checkpoint's
/// seq, root and parent.
#[derive(Default)]
pub(crate) struct Dead {
    /// Each dead checkpoint's seq and root, with the latest signer epoch it died in.
    dead: BTreeMap<Key, u64>,
    /// The live checkpoint recorded at each dead one's seq and root, with its epoch and parent.
    revived: BTreeMap<Key, (u64, Option<Key>)>,
    /// The parents of the checkpoints at each seq and root that were marked dead for themselves.
    own: BTreeMap<Key, BTreeSet<Option<Key>>>,
}

/// A checkpoint's seq and root.
type Key = (u64, String);

/// The signer epoch `checkpoint` signs, zero for one before v3.
fn epoch_of(checkpoint: &Checkpoint) -> u64 {
    checkpoint.v3.as_ref().map_or(0, |v3| v3.epoch)
}

/// The seq and root of `checkpoint`'s parent, if it names one.
fn parent_of(checkpoint: &Checkpoint) -> Option<Key> {
    checkpoint.parent.map(|parent| (parent.seq, parent.root.to_string()))
}

impl Dead {
    /// Marks `checkpoint` dead for itself.
    pub(crate) fn kill(&mut self, checkpoint: &Checkpoint) {
        let key = (checkpoint.seq, checkpoint.root.clone());
        self.mark(key, parent_of(checkpoint), epoch_of(checkpoint), true);
    }

    /// Marks the checkpoint at `key` over `parent` dead through `epoch`, for itself when `own`, or else for its parent.
    /// The live record at `key` goes when it is over the same parent in `epoch` or an earlier one. That checkpoint is
    /// the one marked dead now.
    fn mark(&mut self, key: Key, parent: Option<Key>, epoch: u64, own: bool) {
        if self.revived.get(&key).is_some_and(|(again, over)| *again <= epoch && *over == parent) {
            self.revived.remove(&key);
        }
        if own {
            self.own.entry(key.clone()).or_default().insert(parent);
        }
        let dead = self.dead.entry(key).or_insert(epoch);
        *dead = (*dead).max(epoch);
    }

    /// Returns whether the checkpoint at `key` over `parent`, signed in `epoch`, was marked dead for itself.
    fn dead_in(&self, key: &Key, parent: &Option<Key>, epoch: u64) -> bool {
        let own = self.own.get(key).is_some_and(|parents| parents.contains(parent));
        own && self.dead.get(key).is_some_and(|dead| *dead >= epoch)
    }

    /// Returns whether `work`'s checkpoint is dead: marked dead for itself, or marked dead for its parent while that
    /// parent is.
    pub(crate) fn holds(&self, work: &Work) -> bool {
        let cp = &work.checkpoint;
        let (key, epoch) = ((cp.seq, cp.root.clone()), epoch_of(cp));
        let inherited = self.dead.contains_key(&key) && cp.parent.is_some_and(|parent| self.over_dead(parent, epoch));
        inherited || self.dead_in(&key, &parent_of(cp), epoch)
    }

    /// Returns whether `parent` names a dead checkpoint with no live one recorded beside it. A payout proved against
    /// such a root is gone.
    pub(crate) fn holds_parent(&self, parent: CheckpointParent) -> bool {
        let key = (parent.seq, parent.root.to_string());
        self.dead.contains_key(&key) && !self.revived.contains_key(&key)
    }

    /// Returns whether a checkpoint signed in `epoch` over `parent` is over a dead one. That is one dead at the
    /// parent's seq and root, with no live one recorded there in `epoch` or an earlier one.
    fn over_dead(&self, parent: CheckpointParent, epoch: u64) -> bool {
        let key = (parent.seq, parent.root.to_string());
        parent.has_checkpoint
            && self.dead.contains_key(&key)
            && !self.revived.get(&key).is_some_and(|(again, _)| *again <= epoch)
    }

    /// Returns whether `work` is dead. It is dead when it was marked dead for itself, or is signed over a dead
    /// checkpoint, which marks it dead too. Otherwise, at a dead checkpoint's seq and root, it is recorded as live
    /// there (`revived`). It may be signed in a later epoch than the dead one, or over another parent.
    pub(crate) fn takes(&mut self, work: &Work) -> bool {
        let cp = &work.checkpoint;
        let (key, parent, epoch) = ((cp.seq, cp.root.clone()), parent_of(cp), epoch_of(cp));
        let over_dead = cp.parent.is_some_and(|parent| self.over_dead(parent, epoch));
        if over_dead {
            self.mark(key, parent, epoch, false);
            return true;
        }
        if self.holds(work) {
            return true;
        }
        if self.dead.contains_key(&key) {
            let again = self.revived.entry(key).or_insert((epoch, parent.clone()));
            if epoch < again.0 {
                *again = (epoch, parent);
            }
        }
        false
    }

    /// Marks dead every checkpoint of `works` past `last` that no chain of them from `last` reaches. The vault can
    /// take none of them once `last` is final. `works` are taken in seq order.
    ///
    /// `over_dead` says whether a checkpoint's parent is dead. A checkpoint off the chain over a dead parent is marked
    /// dead for its parent, whichever pass marked that parent. Any other checkpoint off the chain is marked dead for
    /// itself. That includes a checkpoint whose parent's seq and root have a live checkpoint recorded in the
    /// checkpoint's epoch or an earlier one. A checkpoint whose parent is on the chain stays alive, unless it was
    /// marked dead for itself.
    pub(crate) fn off_chain(&mut self, last: &Checkpoint, works: &[Work]) {
        let mut sorted: Vec<&Work> = works.iter().filter(|work| work.checkpoint.seq > last.seq).collect();
        sorted.sort_by_key(|work| work.checkpoint.seq);
        let mut alive = BTreeSet::from([(last.seq, last.root.clone())]);
        for work in sorted {
            let (key, epoch) = ((work.checkpoint.seq, work.checkpoint.root.clone()), epoch_of(&work.checkpoint));
            let parent = parent_of(&work.checkpoint);
            let reached = parent.as_ref().is_some_and(|parent| alive.contains(parent));
            if reached && !self.dead_in(&key, &parent, epoch) {
                alive.insert(key);
                continue;
            }
            let over_dead = work.checkpoint.parent.is_some_and(|parent| self.over_dead(parent, epoch));
            self.mark(key, parent, epoch, !reached && !over_dead);
        }
    }
}

impl<R: CheckpointChain> Poster<R> {
    /// Drops `superseded` and every queued and registered checkpoint signed over it, as dead, raises
    /// `checkpoint_superseded` and tells the sequencer, with the vault's signer and epoch: a checkpoint refused for a
    /// past epoch follows a new one, which the next must be signed under, and with no work left to observe nothing else
    /// would carry it. A fallback link, signed over an earlier checkpoint, stays.
    /// Error cases:
    /// - the registry is poisoned, or the sequencer has stopped
    pub(super) async fn supersede(
        &self,
        superseded: &Checkpoint,
        queued: &mut VecDeque<Work>,
        dead: &mut Dead,
        tx: &mpsc::Sender<Request>,
    ) -> anyhow::Result<()> {
        warn!(
            alert = "checkpoint_superseded",
            superseded_seq = superseded.seq,
            "checkpoint {} superseded, never to be posted: the vault refuses it for good, its stamp past the store's \
             tolerance of block time or its signer epoch past; the next checkpoint is signed over its parent, or, when \
             it follows the last final checkpoint directly or through full intervals, over the newest link of the chain \
             from that parent when there is one",
            superseded.seq
        );
        dead.kill(superseded);
        self.drop_dead(queued, dead)?;
        let signer = self.finalized_signer().await;
        tx.send(Request::CheckpointSuperseded { checkpoint: superseded.clone(), signer })
            .await
            .map_err(|_| anyhow::anyhow!("sequencer stopped"))
    }

    /// Drops from `queued` and the registry the checkpoints `dead` holds, and those signed over one, in seq order.
    /// Error cases:
    /// - the registry is poisoned
    pub(super) fn drop_dead(&self, queued: &mut VecDeque<Work>, dead: &mut Dead) -> anyhow::Result<()> {
        queued.retain(|work| !dead.takes(work));
        if let Some(registry) = &self.registry {
            // A map retains in key order, so a checkpoint's parent is decided before it.
            let mut registry = registry.lock().map_err(|_| anyhow::anyhow!("checkpoint work registry is poisoned"))?;
            registry.retain(|_, work| !dead.takes(work));
        }
        Ok(())
    }

    /// Queues `work` unless the vault can never take it: dead, signed over a dead checkpoint, or reached by no chain from
    /// `settled`, the final checkpoint the worker last dropped the others by (`drop_off_chain`). The sequencer may sign
    /// such a checkpoint before it hears that `settled` is final, as a fallback link beside it, which would otherwise
    /// reach the front of the queue and read as a conflict with the vault's latest checkpoint. Work enters the queue
    /// only here, and `settled` moves only where the queue is dropped by it, so from the first final checkpoint on the
    /// front of the queue is always on a chain from it; before it, a recovery's queue starts at the anchor, then the
    /// chains a recovery sorted from it (`recovery::chains`).
    /// Error cases:
    /// - the registry is poisoned
    pub(super) fn admit(
        &self,
        work: Work,
        settled: Option<&Checkpoint>,
        queued: &mut VecDeque<Work>,
        dead: &mut Dead,
    ) -> anyhow::Result<()> {
        if dead.takes(&work) {
            return Ok(());
        }
        queued.push_back(work);
        match settled {
            Some(settled) => self.drop_off_chain(settled, queued, dead),
            None => Ok(()),
        }
    }

    /// Drops the checkpoints no chain from `last`, final now, reaches (`Dead::off_chain`).
    /// Error cases:
    /// - the registry is poisoned
    pub(super) fn drop_off_chain(
        &self,
        last: &Checkpoint,
        queued: &mut VecDeque<Work>,
        dead: &mut Dead,
    ) -> anyhow::Result<()> {
        let mut works: Vec<Work> = queued.iter().cloned().collect();
        if let Some(registry) = &self.registry {
            let registry = registry.lock().map_err(|_| anyhow::anyhow!("checkpoint work registry is poisoned"))?;
            works.extend(registry.values().cloned());
        }
        dead.off_chain(last, &works);
        self.drop_dead(queued, dead)
    }

    /// The vault's signer and epoch as the latest and finalized blocks agree on them; none where they differ, the
    /// adapter reads no lifecycle, or a read fails.
    async fn finalized_signer(&self) -> Option<(engine_core::types::AccountId, u64)> {
        let latest = self.chain.observe(View::Latest, &[]).await.ok()?.lifecycle?;
        let finalized = self.chain.observe(View::Finalized, &[]).await.ok()?.lifecycle?;
        let named = |evidence: &crate::checkpoints::LifecycleEvidence| (evidence.signer, evidence.signer_epoch);
        (named(&latest) == named(&finalized)).then(|| named(&finalized))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkpoints::DepositCoverage;
    use crate::log::CheckpointParent;
    use engine_core::Fixed;
    use engine_core::eip712::B256;
    use engine_core::staking::UsdcUnits;

    fn work(seq: u64, parent: u64) -> Work {
        let root = |seq: u64| B256::from([seq as u8; 32]);
        Work {
            checkpoint: Checkpoint {
                parent: Some(CheckpointParent { has_checkpoint: true, seq: parent, root: root(parent) }),
                seq,
                root: root(seq).to_string(),
                signature: String::new(),
                pq_signature: None,
                signer: String::new(),
                domain: None,
                deferred_withdrawals: true,
                v3: None,
            },
            liabilities: Fixed::ZERO,
            deposits: 0,
            distributed: UsdcUnits(0),
            authorized: Fixed::ZERO,
            coverage: DepositCoverage::Canonical,
        }
    }

    /// Work signed over a dead checkpoint is dead, and so is work over that; work over a live one is not.
    #[test]
    fn work_over_a_dead_checkpoint_is_dead() {
        let mut dead = Dead::default();
        dead.dead.insert((5, B256::from([5; 32]).to_string()), 0);
        assert!(dead.takes(&work(6, 5)), "over the superseded checkpoint");
        assert!(dead.takes(&work(7, 6)), "over one signed past it");
        assert!(!dead.takes(&work(8, 4)), "over its parent");
    }

    /// Once a checkpoint is final, those no chain from it reaches are dead: the fallback chain once the main checkpoint
    /// it stood beside is final, and the main chain past `secure` once a fallback link is.
    #[test]
    fn checkpoints_off_the_final_ones_chain_are_dead() {
        let log = [work(11, 10), work(15, 10), work(16, 11), work(20, 15)];
        let held = |dead: &Dead| log.iter().map(|work| dead.holds(work)).collect::<Vec<_>>();
        let mut dead = Dead::default();
        dead.off_chain(&log[0].checkpoint, &log);
        assert_eq!(held(&dead), [false, true, false, true], "the fallback chain, once the main checkpoint is final");
        let mut dead = Dead::default();
        dead.off_chain(&log[1].checkpoint, &log);
        assert_eq!(held(&dead), [false, false, true, false], "the main chain, once a fallback link is final");
    }
}
