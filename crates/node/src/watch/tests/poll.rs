//! A poll's judgments, alerts and progress, against a scripted chain and a real follower's copy.

use std::collections::BTreeSet;
use std::time::Duration;

use alloy::primitives::B256;
use engine_core::command::Command;
use engine_core::types::AccountId;

use super::copy::{DOMAIN, checkpoints, open, signer};
use crate::custody::{BlockRef, Observed, PostedCheckpoint};
use crate::test_support::{TestSequencer, capture_alerts_and_resolutions, scratch_dir};
use crate::watch::WatchConfig;
use crate::watch::chain::{HeadVerdict, Scan, WatchChain};
use crate::watch::check::{Checks, Held};
use crate::watch::evidence::Heads;
use crate::watch::following::{Deployment, Following};
use crate::watch::judge::Seen;
use crate::watch::state::StateFile;
use crate::watch::{Watcher, note_readable, note_unreadable};
use engine_wire::PqPublicKey;

pub(super) const FALSE_ROOT: B256 = B256::new([0x66; 32]);

/// A chain whose agreed block, vault state and events a test scripts.
pub(super) struct Scripted {
    pub(super) observed: Observed,
    pub(super) events: Vec<PostedCheckpoint>,
    /// What a check of the posted head's ML-DSA half finds; none for a half that cannot be checked.
    pub(super) verdict: Option<HeadVerdict>,
    /// The key each check of a head's half was asked under.
    pub(super) asked: std::sync::Mutex<Vec<Option<PqPublicKey>>>,
}

impl WatchChain for Scripted {
    async fn observe(&self) -> anyhow::Result<Observed> {
        Ok(self.observed)
    }

    async fn checkpoints(
        &self,
        from: u64,
        to: u64,
        _agreed: BlockRef,
    ) -> anyhow::Result<(Vec<PostedCheckpoint>, BlockRef)> {
        Ok((self.events.iter().filter(|event| (from..=to).contains(&event.block)).copied().collect(), block(to)))
    }

    async fn header(&self, number: u64) -> anyhow::Result<BlockRef> {
        Ok(block(number))
    }

    async fn signers(&self, _at: BlockRef, _epoch: u64) -> anyhow::Result<BTreeSet<AccountId>> {
        Ok([signer()].into())
    }

    async fn head_verdict(
        &self,
        _at: BlockRef,
        _head: (u64, (u64, B256)),
        key: Option<&PqPublicKey>,
    ) -> anyhow::Result<HeadVerdict> {
        self.asked.lock().unwrap().push(key.cloned());
        self.verdict.clone().ok_or_else(|| anyhow::anyhow!("the half is not read"))
    }
}

pub(super) fn block(number: u64) -> BlockRef {
    BlockRef { number, hash: B256::from([number as u8; 32]) }
}

pub(super) fn posted(seq: u64, root: B256, block: u64) -> PostedCheckpoint {
    PostedCheckpoint { seq, root, block, block_hash: B256::ZERO, log_index: 0 }
}

/// The dev watcher config with its data directory in `dir`.
pub(super) fn config(dir: &std::path::Path) -> WatchConfig {
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/watch.toml");
    let text =
        std::fs::read_to_string(source).unwrap().replace("data/watch-alerts", &format!("{}/alerts", dir.display()));
    let text = text.replace("data/watch", &dir.display().to_string());
    // No operator answers: a test's start reads nothing from a node that happens to run on the template's port. The
    // vault is the test sequencer's domain's, whose checkpoints the copy holds.
    let text = text.replace("https://127.0.0.1:8080", "https://127.0.0.1:9");
    let text = text.replace("0xe7f1725E7734CE288F8367e1Bb143E90bb3F0512", &format!("{}", DOMAIN.vault));
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("watch.toml");
    std::fs::write(&path, text).unwrap();
    WatchConfig::load(&path, true).unwrap()
}

/// A watcher over `copy`, a copy of the operator's log, and `chain`, whose walk starts after block `settled`.
pub(super) fn watcher<'a>(
    cfg: &'a WatchConfig,
    copy: &std::path::Path,
    chain: Scripted,
    settled: u64,
) -> Watcher<'a, Scripted> {
    let follower = open(copy);
    let deployment = Deployment { chain_id: DOMAIN.chain_id, vault: DOMAIN.vault };
    let state = StateFile::in_dir(&cfg.data_dir);
    let carried = state.load().unwrap().map(|kept| kept.open).unwrap_or_default();
    Watcher {
        cfg,
        scan: Scan::after(settled),
        checks: Checks::new(cfg.log_grace),
        following: Following::over(follower, deployment, cfg.follow.clone()),
        heads: Heads::open(&cfg.data_dir.join("evidence")).unwrap(),
        state,
        matched: BTreeSet::new(),
        open_postings: carried.iter().map(|posting| (*posting, Seen::Carried)).collect(),
        saved_open: carried,
        last_head: None,
        open: BTreeSet::new(),
        signer: signer(),
        unreadable: None,
        head_checked: None,
        head_unread: None,
        head_rx: tokio::sync::mpsc::unbounded_channel().1,
        chain,
    }
}

/// Runs the test sequencer on `dir` for `count` ticks.
pub(super) async fn ticks(dir: &std::path::Path, count: usize) {
    let node = TestSequencer::start(dir, 1024);
    for _ in 0..count {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
}

#[tokio::test]
async fn a_false_checkpoint_pages_every_poll_and_does_not_hold_the_walk_and_a_restart_pages_it_again() {
    let (operator, dir) = (scratch_dir("watch-poll-operator"), scratch_dir("watch-poll-data"));
    ticks(&operator, 12).await;
    let held = checkpoints(&operator);
    let (honest_seq, honest_root) = held[0];
    let tip = open(&operator).last_seq().unwrap();
    let false_seq = (0..tip).find(|seq| !held.iter().any(|(entry, _)| entry == seq)).expect("a seq with no entry");
    let observed = Observed {
        at: block(20),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: Some((false_seq, FALSE_ROOT)),
        head: None,
        finalized: Some(block(20)),
    };
    let events = vec![posted(honest_seq, honest_root, 5), posted(false_seq, FALSE_ROOT, 10)];
    let cfg = config(&dir);
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();

    let mut first = watcher(
        &cfg,
        &operator,
        Scripted { observed, verdict: None, asked: Default::default(), events: events.clone() },
        0,
    );
    for _ in 0..2 {
        let at = first.chain.observe().await.unwrap().at;
        first.scan.read(&first.chain, at, 1_000).await.unwrap();
        first.judge(&observed).unwrap();
    }
    let paged: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
    assert_eq!(paged.len(), 2, "one page for each poll the checkpoint stays posted: {paged:?}");
    assert!(
        paged
            .iter()
            .all(|alert| alert["alert"] == "watch_root_mismatch" && alert["seq"] == false_seq.to_string().as_str())
    );
    assert_eq!(first.scan.settled_through(), 20, "an open posting does not hold the walk behind a finalized block");
    let kept = StateFile::in_dir(&dir).load().unwrap().expect("the progress is saved");
    assert_eq!((kept.settled_through, kept.open), (20, vec![(false_seq, FALSE_ROOT)]));
    assert!(resolved.try_recv().is_err(), "nothing resolved while the checkpoint is posted");

    // A restart: the walk starts past the false posting's block, and the open posting is judged again.
    let mut restarted = watcher(
        &cfg,
        &operator,
        Scripted { observed, verdict: None, asked: Default::default(), events },
        kept.settled_through,
    );
    restarted.judge(&observed).unwrap();
    let again = alerts.try_recv().expect("the restarted watcher pages the same checkpoint");
    assert_eq!(again["alert"], "watch_root_mismatch");
    assert_eq!(again["seq"], false_seq.to_string().as_str());
}

#[tokio::test]
async fn a_latest_posting_judged_before_the_walk_reads_its_block_is_dropped_once_a_reorganisation_undoes_it() {
    let (operator, dir) = (scratch_dir("watch-poll-latest-operator"), scratch_dir("watch-poll-latest-data"));
    ticks(&operator, 12).await;
    let held = checkpoints(&operator);
    let tip = open(&operator).last_seq().unwrap();
    let false_seq = (0..tip).find(|seq| !held.iter().any(|(entry, _)| entry == seq)).expect("a seq with no entry");
    let mut observed = Observed {
        at: block(40),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: Some((false_seq, FALSE_ROOT)),
        head: None,
        finalized: Some(block(10)),
    };
    let cfg = config(&dir);
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let mut watcher = watcher(
        &cfg,
        &operator,
        Scripted {
            observed,
            verdict: None,
            asked: Default::default(),
            events: vec![posted(false_seq, FALSE_ROOT, 30)],
        },
        0,
    );

    // The vault's latest is judged before the walk has read its block, and again once it has: block 30, past the
    // finalized block, where a reorganisation can still undo it.
    watcher.judge(&observed).unwrap();
    watcher.scan.read(&watcher.chain, block(40), 1_000).await.unwrap();
    watcher.judge(&observed).unwrap();
    let paged: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
    assert_eq!(paged.len(), 2, "paged at each poll: {paged:?}");
    assert!(paged.iter().all(|alert| alert["alert"] == "watch_root_mismatch"));

    // A reorganisation undoes the posting, and the vault's latest is the honest checkpoint again.
    watcher.chain.events.clear();
    observed.latest = Some(held[0]);
    watcher.scan.read(&watcher.chain, block(40), 1_000).await.unwrap();
    watcher.judge(&observed).unwrap();
    assert!(alerts.try_recv().is_err(), "the undone posting is not paged again");
    assert_eq!(resolved.try_recv().expect("the resolution")["alert_resolved"], "watch_root_mismatch");
    let kept = StateFile::in_dir(&dir).load().unwrap().expect("the progress is saved");
    assert_eq!(kept.open, Vec::new(), "the undone posting is not carried to a restart");
}

#[tokio::test]
async fn a_latest_posting_judged_before_the_walk_reads_its_block_is_carried_once_its_block_is_final() {
    let (operator, dir) = (scratch_dir("watch-poll-final-operator"), scratch_dir("watch-poll-final-data"));
    ticks(&operator, 12).await;
    let held = checkpoints(&operator);
    let tip = open(&operator).last_seq().unwrap();
    let false_seq = (0..tip).find(|seq| !held.iter().any(|(entry, _)| entry == seq)).expect("a seq with no entry");
    let mut observed = Observed {
        at: block(40),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: Some((false_seq, FALSE_ROOT)),
        head: None,
        finalized: Some(block(40)),
    };
    let cfg = config(&dir);
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let mut watcher = watcher(
        &cfg,
        &operator,
        Scripted {
            observed,
            verdict: None,
            asked: Default::default(),
            events: vec![posted(false_seq, FALSE_ROOT, 30)],
        },
        0,
    );

    // Judged as the vault's latest before the walk reads its block, then read at a block that is final.
    watcher.judge(&observed).unwrap();
    watcher.scan.read(&watcher.chain, block(40), 1_000).await.unwrap();
    watcher.judge(&observed).unwrap();
    let kept = StateFile::in_dir(&dir).load().unwrap().expect("the progress is saved");
    assert_eq!((kept.settled_through, kept.open), (40, vec![(false_seq, FALSE_ROOT)]), "carried to a restart");

    // A later posting replaces it as the latest and the next pass starts past its block: it is still paged.
    observed.latest = Some(held[0]);
    watcher.scan.read(&watcher.chain, block(40), 1_000).await.unwrap();
    while alerts.try_recv().is_ok() {}
    watcher.judge(&observed).unwrap();
    let paged = alerts.try_recv().expect("the posting is still paged");
    assert_eq!(paged["alert"], "watch_root_mismatch");
    assert_eq!(paged["seq"], false_seq.to_string().as_str());
}

#[tokio::test]
async fn the_newest_head_is_judged_past_the_replicas_window_and_the_link_of_a_head_it_replaces_is_let_go() {
    let (operator, dir) = (scratch_dir("watch-poll-head-operator"), scratch_dir("watch-poll-head-data"));
    ticks(&operator, 12).await;
    let (seq, root) = checkpoints(&operator)[0];
    let link = open(&operator).replica().link_at(seq).expect("the link at the checkpoint's seq").link;
    let mut observed = Observed {
        at: block(20),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: Some((seq, root)),
        head: Some((seq, link)),
        finalized: Some(block(20)),
    };
    let cfg = config(&dir);
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let mut watcher = watcher(
        &cfg,
        &operator,
        Scripted { observed, verdict: None, asked: Default::default(), events: vec![posted(seq, root, 5)] },
        0,
    );

    // The checkpoint at the head's seq matches and settles, which lets go of what the replica kept for it but not
    // the head's link; the replica then goes far past both.
    watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
    watcher.judge(&observed).unwrap();
    assert_eq!(watcher.scan.settled_through(), 20, "the checkpoint settled");
    watcher.following.follower().unwrap().replica_mut().forget_retained();
    watcher.judge(&observed).unwrap();
    assert!(alerts.try_recv().is_err(), "the newest head is still judged against its link, and matches");

    // A newer head replaces it, with the next pass past the checkpoint's block: the replaced head's link is let go.
    watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
    assert!(watcher.scan.events().is_empty(), "the settled checkpoint is not read again");
    let tip = watcher.following.follower().unwrap().last_seq().unwrap();
    observed.head = Some((tip + 10, B256::ZERO));
    watcher.judge(&observed).unwrap();
    let replica = watcher.following.follower().unwrap().replica();
    assert_eq!(replica.link_at(seq), None, "the replaced head's link is let go");
}

#[tokio::test]
async fn a_latest_posting_past_the_last_block_of_a_pass_is_held_until_a_pass_reaches_it() {
    let (operator, dir) = (scratch_dir("watch-poll-held-operator"), scratch_dir("watch-poll-held-data"));
    ticks(&operator, 12).await;
    let held = checkpoints(&operator);
    let tip = open(&operator).last_seq().unwrap();
    let false_seq = (0..tip).find(|seq| !held.iter().any(|(entry, _)| entry == seq)).expect("a seq with no entry");
    let mut observed = Observed {
        at: block(45),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: Some((false_seq, FALSE_ROOT)),
        head: None,
        finalized: Some(block(10)),
    };
    let cfg = config(&dir);
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let mut watcher = watcher(
        &cfg,
        &operator,
        Scripted {
            observed,
            verdict: None,
            asked: Default::default(),
            events: vec![posted(false_seq, FALSE_ROOT, 40)],
        },
        0,
    );

    // A pass that set out, polls ago, to read through block 20 ends; the posting, in block 40, is paged as the latest.
    watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
    watcher.judge(&observed).unwrap();
    // A later checkpoint replaces it as the latest before any pass reaches block 40: it is still paged.
    observed.latest = Some(held[0]);
    watcher.judge(&observed).unwrap();
    let paged: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
    assert_eq!(paged.len(), 2, "paged at both polls: {paged:?}");
    assert!(paged.iter().all(|alert| alert["alert"] == "watch_root_mismatch"));
    assert!(resolved.try_recv().is_err(), "nothing resolved while no pass has reached the posting's block");

    // The next pass reads block 40 and finds it.
    watcher.scan.read(&watcher.chain, block(45), 1_000).await.unwrap();
    watcher.judge(&observed).unwrap();
    assert_eq!(alerts.try_recv().expect("paged again")["alert"], "watch_root_mismatch");
    assert!(resolved.try_recv().is_err());
}

#[tokio::test]
async fn an_open_posting_is_dropped_only_by_a_pass_that_reaches_its_block_and_does_not_show_it() {
    let (operator, dir) = (scratch_dir("watch-poll-drop-operator"), scratch_dir("watch-poll-drop-data"));
    ticks(&operator, 12).await;
    let held = checkpoints(&operator);
    let tip = open(&operator).last_seq().unwrap();
    let false_seq = (0..tip).find(|seq| !held.iter().any(|(entry, _)| entry == seq)).expect("a seq with no entry");
    let cfg = config(&dir);
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let observed = |at, latest| Observed {
        at: block(at),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest,
        head: None,
        finalized: Some(block(10)),
    };

    // Read in block 40, then a poll whose agreed block, and so its pass, falls back to 35: still paged.
    let first = observed(45, Some((false_seq, FALSE_ROOT)));
    let mut watcher = watcher(
        &cfg,
        &operator,
        Scripted {
            observed: first,
            verdict: None,
            asked: Default::default(),
            events: vec![posted(false_seq, FALSE_ROOT, 40)],
        },
        0,
    );
    watcher.scan.read(&watcher.chain, block(45), 1_000).await.unwrap();
    watcher.judge(&first).unwrap();
    let fallen_back = observed(35, Some(held[0]));
    watcher.scan.read(&watcher.chain, block(35), 1_000).await.unwrap();
    watcher.judge(&fallen_back).unwrap();
    let paged: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
    assert_eq!(paged.len(), 2, "paged at both polls: {paged:?}");
    assert!(resolved.try_recv().is_err(), "nothing resolved before a pass reaches block 40");

    // A reorganisation undoes it, and a pass through block 45 no longer shows it: it resolves.
    watcher.chain.events.clear();
    let after = observed(45, Some(held[0]));
    watcher.scan.read(&watcher.chain, block(45), 1_000).await.unwrap();
    watcher.judge(&after).unwrap();
    assert!(alerts.try_recv().is_err(), "the undone posting is not paged again");
    assert_eq!(resolved.try_recv().expect("the resolution")["alert_resolved"], "watch_root_mismatch");
}

#[tokio::test]
async fn a_latest_only_posting_is_dropped_by_a_pass_that_reaches_the_block_it_was_seen_in() {
    let (operator, dir) = (scratch_dir("watch-poll-latest-drop-operator"), scratch_dir("watch-poll-latest-drop-data"));
    ticks(&operator, 12).await;
    let held = checkpoints(&operator);
    let tip = open(&operator).last_seq().unwrap();
    let false_seq = (0..tip).find(|seq| !held.iter().any(|(entry, _)| entry == seq)).expect("a seq with no entry");
    let mut observed = Observed {
        at: block(30),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: Some((false_seq, FALSE_ROOT)),
        head: None,
        finalized: Some(block(10)),
    };
    let cfg = config(&dir);
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    // The posting's block is never read: a reorganisation undid it.
    let mut watcher = watcher(
        &cfg,
        &operator,
        Scripted { observed, verdict: None, asked: Default::default(), events: Vec::new() },
        0,
    );
    watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
    watcher.judge(&observed).unwrap();
    assert_eq!(alerts.try_recv().expect("paged as the latest")["alert"], "watch_root_mismatch");
    // A pass through block 30, the block it was seen in, does not show it, and it is no longer the latest.
    observed.latest = Some(held[0]);
    watcher.scan.read(&watcher.chain, block(30), 1_000).await.unwrap();
    watcher.judge(&observed).unwrap();
    assert!(alerts.try_recv().is_err(), "not paged again");
    assert_eq!(resolved.try_recv().expect("the resolution")["alert_resolved"], "watch_root_mismatch");
}

// The start replays the copy in `block_in_place`, which a multi-threaded runtime alone takes.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_compares_the_posted_head_however_far_its_replay_goes_past_it() {
    let (operator, dir) = (scratch_dir("watch-poll-start-head-operator"), scratch_dir("watch-poll-start-head-data"));
    // More commands after the head than the replica retains links for.
    ticks(&operator, crate::sequencer::replay::RETAINED_LINKS + 40).await;
    let seq = 10;
    let held = super::copy::open_keeping(&operator, &[seq]).replica().link_at(seq).expect("the kept link").link;
    assert_ne!(held, FALSE_ROOT);
    let cfg = config(&dir);
    // The watcher's copy is the operator's log, already checked, so its start fetches nothing.
    let copy = cfg.data_dir.join("copy");
    std::fs::create_dir_all(&copy).unwrap();
    for entry in std::fs::read_dir(&operator).unwrap() {
        let path = entry.unwrap().path();
        std::fs::copy(&path, copy.join(path.file_name().unwrap())).unwrap();
    }
    std::fs::write(copy.join("backfill.checked"), b"").unwrap();
    let observed = Observed {
        at: block(20),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: None,
        head: Some((seq, FALSE_ROOT)),
        finalized: Some(block(20)),
    };
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let _watcher =
        Watcher::open(&cfg, Scripted { observed, verdict: None, asked: Default::default(), events: Vec::new() })
            .await
            .unwrap();
    let paged: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
    let mismatch = paged.iter().find(|alert| alert["alert"] == "watch_head_mismatch").unwrap_or_else(|| {
        panic!("the start compares the head the contract holds against the link it kept: {paged:?}")
    });
    assert_eq!(mismatch["seq"], seq.to_string().as_str());
    assert!(!paged.iter().any(|alert| alert["alert"] == "watch_head_unchecked"), "{paged:?}");
}

#[test]
fn an_unreadable_chain_pages_after_the_grace_at_start_and_in_a_poll_alike_and_resolves_once() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let mut since = None;
    let failure = anyhow::anyhow!("no quorum");
    note_unreadable(&mut since, Duration::from_secs(3600), &failure);
    assert!(alerts.try_recv().is_err(), "within the grace the failure is a warning");
    note_unreadable(&mut since, Duration::ZERO, &failure);
    assert_eq!(alerts.try_recv().expect("the page")["alert"], "watch_chain_unreadable");
    note_readable(&mut since);
    assert_eq!(resolved.try_recv().expect("the resolution")["alert_resolved"], "watch_chain_unreadable");
    note_readable(&mut since);
    assert!(resolved.try_recv().is_err(), "an episode ends once");
}
