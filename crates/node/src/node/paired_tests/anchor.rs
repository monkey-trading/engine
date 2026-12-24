//! The on-chain checkpoint preflight after paired recovery. The finalized checkpoint the chain
//! reports can be a cache's base, a checkpoint in its outstanding work, or one in the log suffix;
//! recovery must hand it to the preflight in each case, and a log ending before it is refused.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use engine_core::Fixed;
use engine_core::types::AccountId;
use tokio::sync::{mpsc, watch};

use crate::checkpoints::{CheckpointChain, Health, Poster, VaultState, View};
use crate::config::NodeConfig;
use crate::log::{Checkpoint, CheckpointDomain, CheckpointParent, LogEntry, Manifest};
use crate::node::paired_tests::harness::{Node, configuration};
use crate::node::preflight;
use crate::node::tests::read_log_and_history_observe;
use crate::sequencer::Request;
use crate::snapshot;
use crate::tee::EnclaveKey;
use crate::test_support::{deposit, sequencer_config};

struct Finalized(VaultState);
impl CheckpointChain for Finalized {
    async fn state(&self, _: View) -> anyhow::Result<VaultState> {
        Ok(self.0.clone())
    }
    async fn post(&self, _: &Checkpoint) -> anyhow::Result<()> {
        unreachable!("startup posts nothing")
    }
}

#[tokio::test]
async fn paired_recovery_hands_the_finalized_checkpoint_to_the_preflight_wherever_it_lies() {
    let (cfg, checkpoints, base) = gated_log("paired-anchor").await;
    let caches = snapshot::candidates_readonly(cfg.snapshots.as_ref().unwrap()).unwrap();
    let newest = seq_of(&caches[0]);
    let in_work = checkpoints
        .iter()
        .find(|checkpoint| checkpoint.seq > base.seq && checkpoint.seq < newest)
        .expect("the newest cache carries outstanding work after its base");
    let last = checkpoints.last().unwrap();
    for (case, finalized) in [("base", &base), ("work", in_work), ("suffix", last)] {
        let copy = copy_of(&cfg, case);
        if case == "suffix" {
            // Recovery then uses an earlier cache, so the finalized checkpoint lies in the suffix.
            for path in snapshot::candidates_readonly(copy.snapshots.as_ref().unwrap()).unwrap() {
                if seq_of(&path) >= finalized.seq {
                    fs::write(path, b"{").unwrap();
                }
            }
        }
        let cache = recover(&copy, finalized).await.unwrap_or_else(|error| panic!("{case}: {error:#}"));
        let cache = cache.unwrap_or_else(|| panic!("{case}: recovery used a paired cache"));
        assert!(cache >= base.seq, "{case}: the cache is gated on the finalized base");
        match case {
            "suffix" => assert!(cache < finalized.seq, "the finalized checkpoint follows the cache"),
            _ => assert_eq!(cache, newest, "{case}: the newest cache recovers"),
        }
    }

    let copy = copy_of(&cfg, "truncated");
    let beyond = Checkpoint { seq: last.seq + 4, root: format!("0x{}", "ab".repeat(32)), ..last.clone() };
    let root = copy.node.log_dir.parent().unwrap().to_owned();
    let before = files(&root);
    assert!(recover(&copy, &beyond).await.is_err(), "a log that ends before the finalized checkpoint is refused");
    assert_eq!(files(&root), before, "the refusal changed no byte");
}

/// A cache serves a start only while the suffix it replays carries the signed parent chain from the
/// cache's checkpoint to the vault's finalized one, as a full start's signer history requires over the
/// whole log: the finalized checkpoint repeated right after itself, in the segment the writer has not
/// listed yet, which the suffix's replay alone accepts, serves no cache.
#[tokio::test]
async fn a_suffix_breaking_the_parent_chain_to_the_finalized_checkpoint_serves_no_cache() {
    let (cfg, _, _) = gated_log("paired-chain").await;
    let copy = copy_of(&cfg, "chain-repeated");
    let dir = &copy.node.log_dir;
    let newest = newest_segment(dir);
    let listed = Manifest::load(dir).unwrap().segments.iter().any(|listed| dir.join(&listed.file) == newest);
    assert!(!listed, "the newest segment is not listed yet");
    let text = fs::read_to_string(&newest).unwrap();
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let (at, finalized) = lines
        .iter()
        .enumerate()
        .filter_map(|(at, line)| match serde_json::from_str::<LogEntry>(line) {
            Ok(LogEntry::Checkpoint(checkpoint)) => Some((at, checkpoint)),
            _ => None,
        })
        .next_back()
        .expect("the newest segment holds a checkpoint");
    let cached = |cfg: NodeConfig, finalized: Checkpoint| async move {
        let parent =
            CheckpointParent { has_checkpoint: true, seq: finalized.seq, root: finalized.root.parse().unwrap() };
        read_log_and_history_observe(&cfg, Some(parent), |_| {}).await.unwrap().0.snapshot_sequence()
    };
    let whole = copy_of(&cfg, "chain-whole");
    assert!(cached(whole, finalized.clone()).await.is_some(), "an unbroken chain serves the cache");
    let repeated = [&lines[..=at], &lines[at..]].concat().concat();
    fs::write(&newest, repeated).unwrap();
    // The journal's MACs made again over the lines as they now stand, as only the enclave could: the start's walk would
    // otherwise refuse the repeated line before any cache is read.
    crate::test_support::end_with_mac(dir);
    assert_eq!(cached(copy, finalized).await, None, "a repeated finalized checkpoint serves no cache");
}

/// The newest segment file in `dir`.
fn newest_segment(dir: &Path) -> PathBuf {
    let names = fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap());
    let newest = names.filter(|name| crate::log::segment_seq(name).is_some()).max().expect("a segment");
    dir.join(newest)
}

/// A gated paired node's log in a directory named for `label`: the chain finalizes its first
/// checkpoint, every later one stays outstanding work, and history catches up after each command so
/// every checkpoint is captured. Returns the stopped node's config, every checkpoint in log order,
/// and the finalized one.
pub(super) async fn gated_log(label: &str) -> (NodeConfig, Vec<Checkpoint>, Checkpoint) {
    let mut cfg = configuration(label);
    cfg.node.checkpoint_every = 2;
    let (work, mut sent) = mpsc::channel(1024);
    let node = Node::start_gated(cfg, CheckpointParent::default(), work).await.unwrap();
    node.submit(crate::test_support::empty_custody_frontier()).await;
    let mut checkpoints = Vec::new();
    let mut n = 0;
    while checkpoints.is_empty() {
        node.submit(deposit(1, &format!("anchor-{n}"))).await;
        n += 1;
        while let Ok(work) = sent.try_recv() {
            checkpoints.push(work.checkpoint);
        }
    }
    let base = checkpoints[0].clone();
    node.tx
        .send(Request::CheckpointStatus {
            latest: None,
            posted: Some(base.seq),
            health: Some(Health::Healthy),
            lifecycle: None,
        })
        .await
        .unwrap();
    for _ in 0..12 {
        node.submit(deposit(1, &format!("anchor-{n}"))).await;
        n += 1;
        node.history_caught_up().await;
    }
    let (cfg, reader) = node.stop().await;
    drop(reader);
    while let Ok(work) = sent.try_recv() {
        checkpoints.push(work.checkpoint);
    }
    (cfg, checkpoints, base)
}

/// Runs the node's read-only recovery and its preflight against a chain whose finalized checkpoint
/// is `finalized`, the way startup does; returns the cache recovery used.
async fn recover(cfg: &NodeConfig, finalized: &Checkpoint) -> anyhow::Result<Option<u64>> {
    let key = EnclaveKey::test_key();
    let parent = CheckpointParent { has_checkpoint: true, seq: finalized.seq, root: finalized.root.parse()? };
    let mut anchor = None;
    let (log, _plan) = read_log_and_history_observe(cfg, Some(parent), |entry| {
        if let LogEntry::Checkpoint(checkpoint) = entry
            && checkpoint.seq == parent.seq
        {
            anchor = Some(checkpoint.clone());
        }
    })
    .await?;
    let poster = Poster {
        registry: None,
        chain: Finalized(VaultState {
            height: 0,
            signer: AccountId(key.address()),
            checkpoint: Some((finalized.seq, finalized.root.clone())),
            balance: Fixed::ZERO,
            deposits: 0,
            deposited: Fixed::ZERO,
            distributions_paid: Fixed::ZERO,
        }),
        domain: CheckpointDomain { chain_id: cfg.custody.chain_id, vault: cfg.custody.vault.parse()? },
        signer: AccountId(key.address()),
        retry: Duration::from_millis(1),
        pending_deposits_critical_after: Duration::from_secs(1),
        post_withheld: Default::default(),
        episodes: Default::default(),
        relayer_gas: None,
        struck: Default::default(),
    };
    let mut seq_cfg = sequencer_config(&cfg.node.log_dir, watch::channel(Manifest::default()).0);
    seq_cfg.checkpoint_parent = parent;
    seq_cfg.checkpoints = Some(mpsc::channel(1).0);
    preflight::authorize(Some((&poster, anchor.as_ref())), Some((&log, &seq_cfg, AccountId(key.address()))), false)
        .await?;
    Ok(log.snapshot_sequence())
}

/// A fresh node config holding copies of `cfg`'s log and cache directories.
pub(super) fn copy_of(cfg: &NodeConfig, case: &str) -> NodeConfig {
    let mut copy = configuration(&format!("paired-anchor-{case}"));
    copy.node.checkpoint_every = cfg.node.checkpoint_every;
    let dirs = [
        (&cfg.node.log_dir, &copy.node.log_dir),
        (&cfg.snapshots.as_ref().unwrap().dir, &copy.snapshots.as_ref().unwrap().dir),
    ];
    for (from, to) in dirs {
        fs::create_dir_all(to).unwrap();
        for entry in fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
        }
    }
    copy
}

/// Every file under `root` and its bytes.
fn files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut result = BTreeMap::new();
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            result.extend(files(&path));
        } else {
            result.insert(path.clone(), fs::read(path).unwrap());
        }
    }
    result
}

/// The checkpoint seq a cache file is named for.
pub(super) fn seq_of(path: &Path) -> u64 {
    path.file_name().unwrap().to_str().unwrap()[..20].parse().unwrap()
}
