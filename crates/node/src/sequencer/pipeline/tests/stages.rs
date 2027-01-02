//! Tests the instants that the sequencer marks on a traced command (`metrics::stages`). The sync stage ends when the
//! log holds the entries, so a sync that the disk holds appears there. The sequencer's delay in releasing a durable
//! batch appears in the release stage.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use engine_core::command::Command;
use tokio::sync::{broadcast, mpsc, oneshot, watch};

use super::{Batch, Gated, Sequencer, Verdict, dev_config, released, sample_around, scratch_dir, sequencer_config};
use crate::log::Manifest;
use crate::metrics::stages::{OrderStages, OrderTrace, StageTimes};
use crate::sequencer::Request;

/// The time a sync is held before the test lets it finish, far over what the sequencer's own work takes in a test.
const HELD: Duration = Duration::from_millis(300);

impl Gated {
    /// Sends a traced tick, holds its sync for `held` and lets it pass, and returns the time it spent in each stage.
    async fn traced(&self, held: Duration) -> StageTimes {
        let (reply, rx) = oneshot::channel();
        let trace = OrderTrace::new();
        let admitted = Instant::now();
        self.tx.send(Request::Traced { cmd: Command::Tick, reply, trace: trace.clone() }).await.unwrap();
        self.sync_started();
        tokio::time::sleep(held).await;
        self.permits.send(Verdict::Pass).unwrap();
        released(rx, "the traced tick's reply").await;
        let received = Instant::now();
        let (viewed, durable) = (received, received);
        let stages = OrderStages { admitted, submitted: admitted, trace, received, viewed, durable };
        stages.times().expect("every instant is marked once the reply is released")
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sync_the_disk_holds_is_in_the_sync_stage_and_in_no_stage_of_the_nodes_own() {
    let node = Gated::start("pipeline-stages-held");
    let times = node.traced(HELD).await;
    let sync = times.0[3];
    assert!(sync >= HELD, "the sync stage holds the hold: {times:?}");
    let own = times.0.iter().sum::<Duration>() - sync;
    assert!(own < HELD / 2, "the other stages do not: {times:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unheld_sync_leaves_every_stage_under_half_the_hold() {
    let node = Gated::start("pipeline-stages-quick");
    let times = node.traced(Duration::ZERO).await;
    assert!(times.0.iter().all(|stage| *stage < HELD / 2), "{times:?}");
}

/// The sequencer delays `complete` by `DELAY` after the sync thread has finished, as a busy sequencer does.
const DELAY: Duration = Duration::from_millis(250);

#[tokio::test(flavor = "multi_thread")]
async fn the_sequencers_delay_in_releasing_a_durable_batch_is_in_the_release_stage_not_the_sync() {
    let dir = scratch_dir("pipeline-stages-release");
    let (stream, _) = broadcast::channel(256);
    let (withdrawals, _custody) = mpsc::unbounded_channel();
    let clock = Arc::new(crate::clock::test_clock::TestClock::default());
    let cfg = crate::sequencer::SequencerConfig {
        clock: clock.clone(),
        ..sequencer_config(&dir, watch::channel(Manifest::default()).0)
    };
    let mut seq = Sequencer::recover(cfg, Arc::new(crate::tee::EnclaveKey::test_key()), stream, withdrawals).unwrap();
    let synced = Arc::new(AtomicUsize::new(0));
    let counted = synced.clone();
    seq.pipeline_with_syncs(move |job| {
        job.sync()?;
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(())
    })
    .unwrap();
    let weighting = dev_config().genesis.params.toxicity.notional.expect("the dev config weighs by notional");
    seq.carry_toxicity_notional(weighting).unwrap();
    seq.activate_protocol().unwrap();
    seq.genesis(&dev_config().genesis).unwrap();
    seq.trust(sample_around(clock.as_ref())).unwrap();
    // One traced tick, staged and handed to the sync thread, whose sync is done long before the sequencer takes it.
    let admitted = Instant::now();
    let trace = OrderTrace::new();
    trace.picked(Instant::now());
    let events = seq.sequence(Command::Tick).unwrap().unwrap().to_vec();
    let (reply, rx) = oneshot::channel();
    let batch = Batch { replies: vec![(reply, events)], traces: vec![trace.clone()], ..Batch::default() };
    let release = seq.stage(batch).unwrap();
    let begun = synced.load(Ordering::SeqCst);
    seq.submit(release).unwrap();
    for _ in 0..400 {
        if synced.load(Ordering::SeqCst) > begun {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(synced.load(Ordering::SeqCst) > begun, "the sync thread finished the batch");
    tokio::time::sleep(DELAY).await;
    seq.complete(Ok(())).unwrap();
    released(rx, "the traced tick's reply").await;
    let received = Instant::now();
    let stages = OrderStages { admitted, submitted: admitted, trace, received, viewed: received, durable: received };
    let times = stages.times().expect("every instant is marked");
    assert!(times.0[3] < DELAY / 2, "the sync took what the disk took, not the delay: {times:?}");
    assert!(times.0[4] >= DELAY - Duration::from_millis(20), "the release holds the delay: {times:?}");
}
