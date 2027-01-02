//! A test sequencer that a promotion started from a member's copy, under the standby key it made the vault's signer.

use std::path::Path;
use std::sync::Arc;

use tokio::sync::{broadcast, mpsc, watch};

use crate::clock::{Clock, SystemClock};
use crate::log::{CheckpointParent, Manifest};
use crate::sequencer::{ReplayedLog, Sequencer, SequencerConfig};
use crate::tee::EnclaveKey;
use crate::test_support::{TestSequencer, sample_around, sequencer_config, stats};

impl TestSequencer {
    /// The sequencer a promoted member starts on the copy in `dir`, its replica finished as `log`
    /// (`Follower::into_promoted_log`), under `key`, the standby key the promotion made the vault's signer, anchored at
    /// the vault's checkpoint `parent`: what it sequences goes on the copy past the outgoing signer's commands.
    pub fn promoted(dir: &Path, log: ReplayedLog, key: Arc<EnclaveKey>, parent: CheckpointParent) -> Self {
        Self::promoted_resuming(dir, log, key, parent, None)
    }

    /// Starts the sequencer that `promoted` starts, and first queues the record of `rollback`. That is the rollback the
    /// promotion's cut kept beside the copy, which a promoted start records first (`Sequencer::resume_kept_rollback`).
    pub fn promoted_resuming(
        dir: &Path,
        log: ReplayedLog,
        key: Arc<EnclaveKey>,
        parent: CheckpointParent,
        rollback: Option<engine_core::pre_open::Rollback>,
    ) -> Self {
        let (stream, _) = broadcast::channel(1024);
        let (withdrawals_tx, withdrawals) = mpsc::unbounded_channel();
        let (manifest_tx, manifest) = watch::channel(Manifest::default());
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let cfg =
            SequencerConfig { checkpoint_parent: parent, clock: clock.clone(), ..sequencer_config(dir, manifest_tx) };
        let metrics = cfg.metrics.clone();
        let mut seq = Sequencer::recover_from(log, cfg, key, stream.clone(), withdrawals_tx).expect("it recovers");
        if let Some(rollback) = rollback {
            seq.resume_kept_rollback(dir, rollback).expect("the rollback is recorded");
        }
        let stats = stats();
        seq.track_stats(stats.clone());
        let (derived, history) = (seq.derived_rows(), seq.history());
        seq.pipeline_log_syncs().expect("log sync thread");
        seq.trust(sample_around(clock.as_ref())).expect("trusted time");
        let (marks_tx, marks_rx) = mpsc::channel(crate::history::marks::run::QUEUE);
        seq.track_marks(marks_tx);
        let (tx, rx) = mpsc::channel(64);
        let task = tokio::spawn(seq.run(rx));
        Self { tx, stream, manifest, withdrawals, metrics, marks_rx: Some(marks_rx), stats, derived, history, task }
    }
}
