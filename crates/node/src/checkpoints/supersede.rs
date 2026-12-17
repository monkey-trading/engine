//! The checkpoint worker's side of a checkpoint the vault refuses for good: its reservation already marks it
//! superseded (`rpc::submission::supersede`), so the worker drops it and every checkpoint signed past it, raises
//! `checkpoint_superseded` and tells the sequencer, which signs the next over its parent.

use std::collections::{BTreeSet, VecDeque};

use tokio::sync::mpsc;
use tracing::warn;

use crate::checkpoints::{CheckpointChain, Poster, View, Work};
use crate::log::Checkpoint;
use crate::sequencer::Request;

/// The checkpoints superseded, or signed past one, by seq and root: work over one of them is dropped as it arrives,
/// as the sequencer may sign over a superseded checkpoint before it hears of it.
#[derive(Default)]
pub(super) struct Dead(BTreeSet<(u64, String)>);

impl Dead {
    /// Whether `work` is signed over a dead checkpoint, which makes it dead too.
    pub(super) fn takes(&mut self, work: &Work) -> bool {
        let cp = &work.checkpoint;
        let over_dead = cp
            .parent
            .is_some_and(|parent| parent.has_checkpoint && self.0.contains(&(parent.seq, parent.root.to_string())));
        if over_dead {
            self.0.insert((cp.seq, cp.root.clone()));
        }
        over_dead
    }
}

impl<R: CheckpointChain> Poster<R> {
    /// Drops `superseded` and every queued and registered checkpoint past it, as dead, raises `checkpoint_superseded`
    /// and tells the sequencer, with the vault's signer and epoch: a checkpoint refused for a past epoch follows a new
    /// one, which the next must be signed under, and with no work left to observe nothing else would carry it.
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
             tolerance of block time or its signer epoch past; the next checkpoint is signed over its parent",
            superseded.seq
        );
        let past = |work: &Work| work.checkpoint.seq >= superseded.seq;
        dead.0.extend(
            queued.iter().filter(|work| past(work)).map(|work| (work.checkpoint.seq, work.checkpoint.root.clone())),
        );
        dead.0.insert((superseded.seq, superseded.root.clone()));
        queued.retain(|work| !past(work));
        if let Some(registry) = &self.registry {
            registry
                .lock()
                .map_err(|_| anyhow::anyhow!("checkpoint work registry is poisoned"))?
                .retain(|seq, _| *seq < superseded.seq);
        }
        let signer = self.finalized_signer().await;
        tx.send(Request::CheckpointSuperseded { checkpoint: superseded.clone(), signer })
            .await
            .map_err(|_| anyhow::anyhow!("sequencer stopped"))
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
        dead.0.insert((5, B256::from([5; 32]).to_string()));
        assert!(dead.takes(&work(6, 5)), "over the superseded checkpoint");
        assert!(dead.takes(&work(7, 6)), "over one signed past it");
        assert!(!dead.takes(&work(8, 4)), "over its parent");
    }
}
