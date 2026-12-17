//! When the vault pays what a checkpoint proves: once its challenge window has passed, and outside the cap on
//! payments against young checkpoints once it is no longer young, as the vault's checkpoint store gives both times.
//! The sequencer registers the checkpoints its unpaid authorizations name, and the checkpoint worker reads their
//! times at each finalized block it observes, a bounded number at a time.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;
use tracing::debug;

use crate::checkpoints::{CheckpointChain, LifecycleEvidence, Poster};
use crate::sequencer::Request;

/// The checkpoint seqs whose times the sequencer still lacks.
pub(crate) type TimesRegistry = Arc<Mutex<BTreeSet<u64>>>;

/// Checkpoints whose times one finalized observation reads.
pub(crate) const TIMES_PER_READ: usize = 16;

/// What the checkpoint store gives for checkpoint `seq`, in Unix seconds: the end of its challenge window, from
/// which a withdrawal or claim proven against it pays, and when it stops being young, from which the cap on
/// payments against young checkpoints no longer counts it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckpointTimes {
    pub seq: u64,
    pub payable_from: u64,
    pub uncapped_from: u64,
}

impl<R: CheckpointChain> Poster<R> {
    /// Reads the times of the first `TIMES_PER_READ` checkpoints `wanted` names at the block of `evidence`, and
    /// hands those the store holds to the sequencer, which takes them out of `wanted`. A failed read is retried
    /// at the next finalized observation.
    /// Error cases:
    /// - the registry is poisoned or the sequencer stopped
    pub(super) async fn read_times(
        &self,
        evidence: &LifecycleEvidence,
        wanted: &TimesRegistry,
        tx: &mpsc::Sender<Request>,
    ) -> anyhow::Result<()> {
        let seqs: Vec<u64> = wanted
            .lock()
            .map_err(|_| anyhow::anyhow!("checkpoint times registry is poisoned"))?
            .iter()
            .take(TIMES_PER_READ)
            .copied()
            .collect();
        if seqs.is_empty() {
            return Ok(());
        }
        let times = match self.chain.checkpoint_times(evidence, &seqs).await {
            Ok(times) => times,
            Err(error) => {
                debug!("checkpoint times are read again at the next finalized block: {error:#}");
                return Ok(());
            }
        };
        if times.is_empty() {
            return Ok(());
        }
        tx.send(Request::CheckpointTimes(times)).await.map_err(|_| anyhow::anyhow!("sequencer stopped"))
    }
}
