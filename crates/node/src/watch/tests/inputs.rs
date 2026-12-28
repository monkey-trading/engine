//! The input judgment in a watcher's poll, over a real follower's copy: a checkpoint posted after the log head at its
//! seq was replaced, which lets the seq go, is still held and judged once its block is final, on the counters the copy
//! keeps beside its digest. So is one whose entry a gap the copy took from chain lacks, on the digest and counters the
//! gap's edge proved, which the copy also compares the store's digest with.

use std::collections::{BTreeMap, BTreeSet};

use alloy::primitives::{Address, B256, Bytes, address};
use alloy::sol_types::{SolCall, SolValue};
use engine_core::command::Command;
use engine_core::types::AccountId;

use super::copy::{DOMAIN, checkpoints, open, signer};
use super::gap::gapped;
use super::poll::{Scripted, block, config, posted, ticks, watcher};
use crate::checkpoints::store::StoredCheckpoint;
use crate::custody::{BlockRef, Observed, PostedCheckpoint};
use crate::test_support::{TestSequencer, capture_alerts_and_resolutions, scratch_dir};
use crate::watch::chain::{HeadVerdict, WatchChain};
use crate::watch::following::{Deployment, Following};
use crate::watch::inputs::Inputs;
use crate::watch::inputs::abi::sourceOfCall;

const INPUT_PROOF: Address = address!("0x00000000000000000000000000000000000000f1");

/// `Scripted`, with a store that keeps what a test sets and an input proof that resolves no source, so a judgment
/// reads nothing more and finds nothing.
struct Counting {
    inner: Scripted,
    stored: BTreeMap<u64, StoredCheckpoint>,
}

impl WatchChain for Counting {
    async fn observe(&self) -> anyhow::Result<Observed> {
        self.inner.observe().await
    }

    async fn checkpoints(&self, from: u64, to: u64, at: BlockRef) -> anyhow::Result<(Vec<PostedCheckpoint>, BlockRef)> {
        self.inner.checkpoints(from, to, at).await
    }

    async fn header(&self, number: u64) -> anyhow::Result<BlockRef> {
        self.inner.header(number).await
    }

    async fn signers(&self, at: BlockRef, epoch: u64) -> anyhow::Result<BTreeSet<AccountId>> {
        self.inner.signers(at, epoch).await
    }

    async fn stored(&self, _: BlockRef, seq: u64) -> anyhow::Result<StoredCheckpoint> {
        Ok(self.stored.get(&seq).cloned().unwrap_or_else(StoredCheckpoint::absent))
    }

    async fn head_verdict(
        &self,
        at: BlockRef,
        head: (u64, (u64, B256)),
        key: Option<&engine_wire::PqPublicKey>,
    ) -> anyhow::Result<HeadVerdict> {
        self.inner.head_verdict(at, head, key).await
    }

    async fn view(&self, _: BlockRef, _: &'static str, to: Address, data: Bytes) -> anyhow::Result<Bytes> {
        assert_eq!(to, INPUT_PROOF);
        sourceOfCall::abi_decode(&data)?;
        Ok(Address::ZERO.abi_encode().into())
    }
}

#[tokio::test]
async fn a_checkpoint_posted_after_the_head_at_its_seq_was_replaced_is_held_and_judged_on_the_counters_kept() {
    let (operator, dir) = (scratch_dir("watch-inputs-released-operator"), scratch_dir("watch-inputs-released-data"));
    ticks(&operator, 24).await;
    let (seq, root) = checkpoints(&operator)[0];
    let root = B256::from(root.0);
    let copy = open(&operator);
    let (link, tip) = (copy.replica().link_at(seq).expect("the link").link, copy.replica().last_seq().unwrap());
    let tip_link = copy.replica().link_at(tip).expect("the tip's link").link;
    let digest = copy.replica().inputs_at(seq).expect("the digest at the checkpoint entry");
    drop(copy);
    let mut observed = Observed {
        at: block(20),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: None,
        head: Some((seq, link)),
        finalized: Some(block(20)),
    };
    let cfg = config(&dir);
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let scripted = Scripted { observed, verdict: None, asked: Default::default(), events: Vec::new() };
    let mut watcher = watcher(&cfg, &operator, Counting { inner: scripted, stored: BTreeMap::new() }, 0);
    let deployment = (DOMAIN.chain_id, Address::from(DOMAIN.vault.0));
    watcher.inputs = Some(Inputs::open(&cfg.data_dir, deployment, INPUT_PROOF, 3_600).unwrap());

    // The head at the checkpoint's seq, then one at the tip: no posting names the seq yet, so it is let go.
    watcher.judge(&observed).unwrap();
    observed.head = Some((tip, tip_link));
    watcher.judge(&observed).unwrap();

    // The checkpoint lands in block 5, which is not final yet.
    observed.finalized = Some(block(4));
    watcher.chain.inner.events = vec![posted(seq, root, 5)];
    let record = StoredCheckpoint {
        root,
        inputs: digest,
        signer: Address::from(signer().0),
        epoch: 1,
        ..StoredCheckpoint::absent()
    };
    watcher.chain.stored.insert(seq, record);
    watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
    watcher.read_stored(&observed).await;
    watcher.judge_inputs(&observed).await.unwrap();
    let held = |watcher: &crate::watch::Watcher<'_, Counting>| {
        watcher.inputs.as_ref().expect("the judgment runs").pending(&(seq, root))
    };
    assert!(held(&watcher), "held, on the counters the copy kept past the seq's release");

    // Once its block is final, it is judged and lets its posting settle.
    observed.finalized = Some(block(20));
    watcher.judge_inputs(&observed).await.unwrap();
    assert!(!held(&watcher), "judged once final");
    let paged: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
    assert!(!paged.iter().any(|alert| alert["alert"].starts_with("watch_inputs")), "{paged:?}");
}

/// The test sequencer's log in `dir`, counting its inputs from right after its genesis, then `count` ticks; the seq
/// the counters are recorded at.
async fn counted_ticks(dir: &std::path::Path, count: usize) -> u64 {
    let node = TestSequencer::start(dir, 1024);
    let counted_from = node.next_seq().await;
    node.count_inputs().await;
    for _ in 0..count {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
    counted_from
}

/// On a log that counts its inputs, a checkpoint whose entry a gap the copy took from chain lacks keeps the digest and
/// counters the gap's edge proved once its seq is let go: a record of another digest pages Critical
/// `watch_checkpoint_mismatch` on the inputs, and a record of that digest is held until its block is final and judged
/// then, on those counters.
#[tokio::test]
async fn a_checkpoint_a_gap_lacks_is_compared_and_judged_on_the_proved_inputs_once_its_seq_is_let_go() {
    let (operator, dir) = (scratch_dir("watch-inputs-gap-operator"), scratch_dir("watch-inputs-gap-data"));
    let counted_from = counted_ticks(&operator, 24).await;
    let counted: Vec<(u64, B256)> =
        checkpoints(&operator).into_iter().filter(|(seq, _)| *seq >= counted_from).collect();
    let ((before, _), (seq, root)) = (counted[0], counted[1]);
    let whole = open(&operator).replica().inputs_at(seq).expect("the digest a whole replay holds there");
    assert!(!whole.is_zero(), "the counters are recorded, so the digest is not zero");
    let mut follower = gapped(&operator, "watch-inputs-gap-copy", (before + 1, seq), false);
    let proved = follower.replica().proved(seq).expect("the gap's edge proved the checkpoint");
    assert_eq!(proved.inputs, whole, "the digest a whole replay holds there");
    follower.release(seq);
    follower.forget_root(seq);
    let held = (follower.replica().inputs_at(seq), follower.replica().counters_at(seq));
    assert_eq!(held, (Some(proved.inputs), Some(proved.counters)), "kept past the seq's release");

    let mut observed = Observed {
        at: block(20),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: Some((seq, root)),
        head: None,
        finalized: Some(block(4)),
    };
    let cfg = config(&dir);
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let events = vec![posted(seq, root, 5)];
    let scripted = Scripted { observed, verdict: None, asked: Default::default(), events };
    let mut watcher = watcher(&cfg, &operator, Counting { inner: scripted, stored: BTreeMap::new() }, 0);
    let deployment = Deployment { chain_id: DOMAIN.chain_id, vault: DOMAIN.vault };
    watcher.following = Following::over(follower, deployment, cfg.follow.clone());
    let vault = (DOMAIN.chain_id, Address::from(DOMAIN.vault.0));
    watcher.inputs = Some(Inputs::open(&cfg.data_dir, vault, INPUT_PROOF, 3_600).unwrap());
    let record = |inputs: B256| StoredCheckpoint {
        root,
        prefix: proved.prefix,
        stamp: proved.stamp,
        inputs,
        signer: Address::from(signer().0),
        epoch: 1,
        ..StoredCheckpoint::absent()
    };

    // A record of another digest differs on the inputs.
    watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
    watcher.stored.insert((seq, root), record(B256::repeat_byte(0x77)));
    watcher.judge(&observed).unwrap();
    let paged: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
    let mismatch = paged.iter().find(|alert| alert["alert"] == "watch_checkpoint_mismatch").expect("a page");
    assert_eq!(mismatch["field"], "inputs", "{paged:?}");

    // A record of the proved digest is held while its block is not final, and judged once it is.
    watcher.stored.insert((seq, root), record(proved.inputs));
    watcher.judge_inputs(&observed).await.unwrap();
    let pending = |watcher: &crate::watch::Watcher<'_, Counting>| {
        watcher.inputs.as_ref().expect("the judgment runs").pending(&(seq, root))
    };
    assert!(pending(&watcher), "held on the counters the gap's edge proved");
    observed.finalized = Some(block(20));
    watcher.judge_inputs(&observed).await.unwrap();
    assert!(!pending(&watcher), "judged once final");
    let paged: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
    assert!(!paged.iter().any(|alert| alert["alert"].starts_with("watch_inputs")), "{paged:?}");
    assert!(!paged.iter().any(|alert| alert["alert"] == "watch_checkpoint_mismatch"), "{paged:?}");
}
