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

use std::time::Duration;

use engine_core::command::Command;
use engine_core::eip712::B256;

use super::copy::{DOMAIN, signer};
use super::poll::{Scripted, block, config, posted};
use crate::archive::range_seqs;
use crate::archive::scenario::{until, uploading};
use crate::archive::stand_in::{StandIn, Vault, checkpoints, newest_checkpoint};
use crate::custody::Observed;
use crate::metrics::Metrics;
use crate::tee::EnclaveKey;
use crate::test_support::{TestSequencer, capture_alerts_and_resolutions, deposit, scratch_dir};
use crate::watch::Watcher;
use crate::watch::check::Held;

/// The root of the forged checkpoint.
const FALSE_ROOT: B256 = B256::new([0x66; 32]);

// The start replays the copy in `block_in_place`, which a multi-threaded runtime alone takes.
#[tokio::test(flavor = "multi_thread")]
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

    println!("==> 3. a watcher starts with nothing kept and no operator serving: it reads the bucket alone");
    let cfg = late_config(&scratch_dir("watch-late-data"), &bucket);
    // The vault's events: the node's two checkpoints, then the forged one, the vault's latest.
    let events: Vec<_> = honest
        .iter()
        .chain(&[(false_seq, FALSE_ROOT)])
        .zip(1..)
        .map(|((seq, root), block)| posted(*seq, *root, block))
        .collect();
    let at = block(events.len() as u64);
    let observed = Observed {
        at,
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: Some((false_seq, FALSE_ROOT)),
        head: None,
        finalized: Some(at),
    };
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let mut watcher = Watcher::open(
        &cfg,
        Scripted { observed, verdict: None, asked: Default::default(), events },
        Default::default(),
    )
    .await
    .expect("the watcher starts from the bucket");
    let follower = watcher.following.follower().expect("the copy is followed");
    assert_eq!(
        follower.last_seq(),
        Some(newest),
        "the forged checkpoint is not one the bucket holds, so the node's is the one read through"
    );

    println!("==> 4. the node's checkpoints match the replay; the forged one names commands nobody serves");
    assert!(watcher.matched.contains(&(newest, newest_root)), "the node's newest checkpoint matched the replay");
    let paged: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
    assert!(
        !paged.iter().any(|alert| alert["alert"] == "watch_root_mismatch"),
        "the node's checkpoints match: {paged:?}"
    );
    let missing = paged
        .iter()
        .find(|alert| alert["alert"] == "watch_log_missing")
        .unwrap_or_else(|| panic!("the forged checkpoint's commands are missing: {paged:?}"));
    assert_eq!(missing["seq"], false_seq.to_string().as_str());
    assert_eq!(missing["kind"], "checkpoint");
    println!(
        "PASS: a late watcher reads the bucket alone; the forged checkpoint's commands {} to {false_seq} are missing",
        newest + 1
    );
}

// ── Helpers ──

/// The dev watcher config with its data in `dir`, for the test log's deployment, whose operator nobody serves,
/// reading `bucket`, and paging commands nobody serves at once.
fn late_config(dir: &std::path::Path, bucket: &StandIn) -> crate::watch::WatchConfig {
    let mut cfg = config(dir);
    (cfg.custody.chain_id, cfg.custody.vault) = (DOMAIN.chain_id, DOMAIN.vault.to_string());
    cfg.follow.operators = vec!["https://127.0.0.1:9".to_owned()];
    cfg.follow.bucket = Some(bucket.url.to_string());
    cfg.follow.pq_key_id = Some(B256::from(EnclaveKey::test_key().pq_public_key().key_id()));
    cfg.log_grace = Duration::ZERO;
    cfg
}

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
