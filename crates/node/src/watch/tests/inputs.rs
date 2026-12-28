//! The input judgment in a watcher's poll, over a real follower's copy: a checkpoint posted after the log head at its
//! seq was replaced, which lets the seq go, is still held and judged once its block is final, on the counters the copy
//! keeps beside its digest.

use std::collections::{BTreeMap, BTreeSet};

use alloy::primitives::{Address, B256, Bytes, address};
use alloy::sol_types::{SolCall, SolValue};
use engine_core::types::AccountId;

use super::copy::{DOMAIN, checkpoints, open, signer};
use super::poll::{Scripted, block, config, posted, ticks, watcher};
use crate::checkpoints::store::StoredCheckpoint;
use crate::custody::{BlockRef, Observed, PostedCheckpoint};
use crate::test_support::{capture_alerts_and_resolutions, scratch_dir};
use crate::watch::chain::{HeadVerdict, WatchChain};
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
