//! The enclave's own recovery holds each of its run ends to one of its seals from its first seal on, on every path a
//! start replays its log, as `recover` wires it: a host that strips the seal before a checkpoint is refused.

use engine_core::command::Command;

use super::*;
use crate::test_support::{TestSequencer, dev_config, scratch_dir, strip_checkpoint_seal};

/// Whether `refused` is the replay's refusal of a run end, or of the seal after it, with its seal stripped.
fn refused_for_a_seal(refused: &anyhow::Error) -> bool {
    let refused = format!("{refused:#}");
    refused.contains("with no pq seal on its last command") || refused.contains("a seal was removed or added")
}

/// A start that replays the whole log.
#[tokio::test]
async fn a_whole_replay_start_refuses_a_run_end_whose_seal_the_host_stripped() {
    let root = scratch_dir("own-seals-whole");
    let mut cfg = dev_config();
    (cfg.node.log_dir, cfg.history.dir) = (root.join("log"), root.join("history"));
    let node = TestSequencer::start_sealing_every_batch(&cfg.node.log_dir, 1024);
    for _ in 0..9 {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
    let stripped = strip_checkpoint_seal(&cfg.node.log_dir, (0, true));
    let key = Arc::new(EnclaveKey::test_key());
    let (marks, metrics) = (marks::startup(&cfg, key.marks_key(), false).unwrap(), Metrics::new());
    let refused = recover(&cfg, (&key, None), None, &marks, None, &metrics).await.err();
    let refused = refused.unwrap_or_else(|| panic!("the start took the run end at seq {stripped} with no seal"));
    assert!(refused_for_a_seal(&refused), "{refused:#}");
}

/// A start that goes on from a daily snapshot, which carries the enclave's last seal before it: a run end after it
/// with its seal stripped is refused, though the replay read no seal of the enclave's before it.
#[tokio::test]
async fn a_start_from_a_daily_snapshot_refuses_a_run_end_whose_seal_the_host_stripped() {
    let written = super::history_tests::Written::run("own-seals-daily").await;
    let cfg = &written.cfg;
    super::history_tests::remove_segments_before(&cfg.node.log_dir, written.snapshot.seq);
    // The first seal after the snapshot's checkpoint may be the one stripped: the snapshot carries the one before it.
    let stripped = strip_checkpoint_seal(&cfg.node.log_dir, (written.snapshot.seq, false));
    let (marks, metrics) = (marks::startup(cfg, written.key.marks_key(), false).unwrap(), Metrics::new());
    let refused = recover(cfg, (&written.key, None), None, &marks, None, &metrics).await.err();
    let refused = refused.unwrap_or_else(|| panic!("the start took the run end at seq {stripped} with no seal"));
    assert!(refused_for_a_seal(&refused), "{refused:#}");
    assert_eq!(metrics.full_replays.get(), 0, "the start replayed the whole log, not from the snapshot");
}
