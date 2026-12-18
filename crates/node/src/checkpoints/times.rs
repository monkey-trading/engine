//! When the vault pays what a checkpoint proves: once its challenge window has passed, and outside the cap on
//! payments against young checkpoints once it is no longer young, as the vault's checkpoint store gives both times.
//! The sequencer registers the checkpoints its unpaid authorizations name, and the checkpoint worker reads their
//! times at each finalized block it observes, a bounded number at a time.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use crate::checkpoints::{CheckpointChain, LifecycleEvidence, Observation, Poster};
use crate::sequencer::Request;

/// The checkpoint seqs whose times the sequencer still lacks.
pub(crate) type TimesRegistry = Arc<Mutex<BTreeSet<u64>>>;

/// Checkpoints whose times one finalized observation reads.
pub(crate) const TIMES_PER_READ: usize = 16;

/// The episode of failing reads of the checkpoint store's times, logged at its start and its end.
pub(super) const TIMES_UNREADABLE: &str = "checkpoint_times_unreadable";

/// The episode of failing reads of the claimable checkpoint's challenge window, logged at its start and its end.
pub(super) const CLAIM_WINDOW_UNREADABLE: &str = "claim_window_unreadable";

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
                if self.episodes.open(TIMES_UNREADABLE) {
                    warn!(
                        "checkpoint times cannot be read from the vault's checkpoint store, so payouts name none; \
                         read again at each finalized block: {error:#}"
                    );
                } else {
                    debug!("checkpoint times are read again at the next finalized block: {error:#}");
                }
                return Ok(());
            }
        };
        if self.episodes.close(TIMES_UNREADABLE) {
            info!("checkpoint times are read from the vault's checkpoint store again");
        }
        if times.is_empty() {
            return Ok(());
        }
        tx.send(Request::CheckpointTimes(times)).await.map_err(|_| anyhow::anyhow!("sequencer stopped"))
    }

    /// When the challenge window of checkpoint `seq`, which a claim can prove against at `at`, ends; none when the
    /// store cannot give it, as the time is the answer's to name, not a condition of the claim.
    pub(super) async fn claim_window(&self, at: &Observation, seq: u64) -> Option<u64> {
        match self.chain.payable_from(at, seq).await {
            Ok(payable_from) => {
                if self.episodes.close(CLAIM_WINDOW_UNREADABLE) {
                    info!("the claimable checkpoint's challenge window is read again");
                }
                payable_from
            }
            Err(error) => {
                if self.episodes.open(CLAIM_WINDOW_UNREADABLE) {
                    warn!("checkpoint {seq}'s challenge window cannot be read, so claim answers name none: {error:#}");
                } else {
                    debug!("checkpoint {seq}'s challenge window could not be read: {error:#}");
                }
                None
            }
        }
    }
}
