//! The watcher's late start, run by `scripts/dev-watch.sh` (`scripts/dev-watch-late.sh`): a real sequencer uploads its
//! log's ranges and its checkpoints' tails to a loopback stand-in for the archive's bucket while a stand-in vault takes
//! its checkpoints; the signer's key posts a false checkpoint, which the vault accepts, and the node stops. A watcher
//! that starts with nothing kept and no operator serving reads the bucket alone, through the newest checkpoint the
//! vault accepted that the bucket holds, and replays it.
//!
//! A forged checkpoint extends the vault's latest, so the commands it sits over are past every tail the vault's own
//! checkpoints name; the bucket holds none of them, and the watcher can only say so: `watch_log_missing`, the range it
//! names being what an availability challenge acts on. A forged root over commands the watcher can get, which is what
//! a watcher that was running sees, is `watch_root_mismatch` (`dev-watch.sh`'s legs and `tests::bucket`).

use std::time::{Duration, Instant};

use engine_core::command::Command;
use engine_core::eip712::B256;

use super::copy::open;
use crate::archive::range_seqs;
use crate::archive::scenario::{until, uploading};
use crate::archive::stand_in::{StandIn, Vault, checkpoints, newest_checkpoint};
use crate::metrics::Metrics;
use crate::standby::archive::ArchiveClient;
use crate::test_support::{TestSequencer, deposit, scratch_dir};
use crate::watch::bucket::fill;
use crate::watch::check::{Checks, Held, Judged, Verdict};

/// The root of the forged checkpoint.
const FALSE_ROOT: B256 = B256::new([0x66; 32]);
/// The grace a late watcher gives commands that no source serves.
const GRACE: Duration = Duration::from_secs(60);

#[tokio::test]
async fn dev_scenario_watch_late_start() {
    let (bucket, dir, vault) = (StandIn::start().await, scratch_dir("watch-late"), Vault::default());

    println!("==> 1. a dev node posts checkpoints to a stand-in vault; their ranges and tails go up to the bucket");
    let node = TestSequencer::start(&dir, 256);
    node.submit(deposit(1_000, "watch-late-deposit")).await;
    let (uploader, sources, metrics) = uploading(&bucket, &dir, Duration::from_secs(3600), &vault);
    sources.send_replace(Some(node.manifest.clone()));
    let running = tokio::spawn(uploader.run());
    let mut honest = Vec::new();
    for _ in 0..2 {
        honest.push(post_next(&node, &dir, &vault, &metrics).await);
    }
    let (newest, newest_root) = *honest.last().expect("a posted checkpoint");
    println!("    the vault holds the node's checkpoint at seq {newest}");

    println!("==> 2. the signer's key posts a false checkpoint past it, the vault accepts it, and the node stops");
    let false_seq = newest + 1;
    vault.post(false_seq, &format!("{FALSE_ROOT:#x}"));
    running.abort();
    node.stop().await;

    println!("==> 3. a watcher with nothing kept reads the bucket alone, through the newest checkpoint it holds");
    let posted: Vec<(u64, B256)> =
        honest.iter().map(|(seq, root)| (*seq, *root)).chain([(false_seq, FALSE_ROOT)]).collect();
    let archive = ArchiveClient::of(bucket.client.clone());
    let copy = scratch_dir("watch-late-copy");
    let read = fill(&archive, &crate::archive::origin::bucket_of(&bucket), &copy, &posted, 4)
        .await
        .expect("the bucket holds the log through the node's checkpoint");
    assert_eq!(
        read, newest,
        "the forged checkpoint is not one the bucket holds, so the node's is the one read through"
    );
    let mut follower = open(&copy);
    assert_eq!(follower.last_seq(), Some(newest));

    println!("==> 4. the node's checkpoint matches the replay; the forged one names commands nobody serves");
    let mut checks = Checks::new(GRACE);
    let now = Instant::now();
    assert_eq!(checks.judge(Judged::Checkpoint(newest, newest_root), &mut follower, now), Verdict::Matches);
    let forged = Judged::Checkpoint(false_seq, FALSE_ROOT);
    assert_eq!(checks.judge(forged, &mut follower, now), Verdict::Waiting);
    assert_eq!(
        checks.judge(forged, &mut follower, now + GRACE),
        Verdict::Missing { from: newest + 1, to: false_seq },
        "watch_log_missing names the range the forged checkpoint covers"
    );
    println!(
        "PASS: a late watcher reads the bucket alone; the forged checkpoint's commands {} to {false_seq} are missing",
        newest + 1
    );
}

// ── Helpers ──

/// Ticks `node` two ranges past the vault's latest checkpoint, takes its newest checkpoint as the vault's latest and
/// finalizes the one before it, and waits for its tail to go up; returns its seq and root.
async fn post_next(node: &TestSequencer, dir: &std::path::Path, vault: &Vault, metrics: &Metrics) -> (u64, B256) {
    let from = vault.latest().map_or(0, |(seq, _)| seq);
    while newest_checkpoint(dir).0 < from + 2 * range_seqs() {
        node.submit(Command::Tick).await;
    }
    let (seq, root) = checkpoints(dir).pop().expect("a checkpoint");
    if let Some((previous, previous_root)) = vault.latest() {
        vault.finalize(previous, &previous_root);
    }
    vault.post(seq, &root);
    until("the new checkpoint's tail", || metrics.archive.tail_seq.get() as u64 == seq).await;
    (seq, root.parse().expect("a root"))
}
