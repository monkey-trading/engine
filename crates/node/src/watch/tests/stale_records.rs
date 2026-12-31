//! A judgment that holds an alert open on a record of the vault's checkpoint store reads that record again. A record
//! read before the posting's block was final may belong to a posting that a reorganisation has since replaced, so the
//! alert resolves only once the watcher reads the replacement.

use std::collections::{BTreeMap, BTreeSet};

use alloy::primitives::{Address, B256};
use engine_core::types::AccountId;

use super::copy::{checkpoints, open, signer};
use super::poll::{Scripted, block, config, posted, ticks, watcher};
use crate::checkpoints::store::StoredCheckpoint;
use crate::custody::{BlockRef, Observed, PostedCheckpoint};
use crate::test_support::{capture_alerts_and_resolutions, scratch_dir};
use crate::watch::chain::{HeadVerdict, WatchChain};

/// A field mismatch paged on a record read before the posting's block was final resolves once a reorganisation has
/// replaced the posting with one whose record matches the copy.
///
/// The copy holds no v3 entry at the posting's seq, so the record is compared with the copy's prefix, inputs digest and
/// timestamp. At the first poll, block 25 is not final, and the record's prefix differs from the copy's, which pages
/// `watch_checkpoint_mismatch`. A reorganisation then replaces the posting with one whose record matches. Within the
/// next two polls, at which the block is final, the watcher reads the record again, resolves the page and keeps the
/// match.
#[tokio::test]
async fn a_field_mismatch_on_a_replaced_posting_is_read_again_and_resolves() {
    let (operator, dir) = (scratch_dir("watch-stale-operator"), scratch_dir("watch-stale-data"));
    ticks(&operator, 12).await;
    let (seq, root) = checkpoints(&operator)[0];
    let (held, inputs) = {
        let opened = open(&operator);
        let replica = opened.replica();
        assert!(replica.last_seq() > Some(seq), "the replica has passed the seq");
        assert!(replica.verified_checkpoint(seq).is_none(), "the copy holds no v3 entry there");
        (replica.link_at(seq).expect("the link at the seq"), replica.inputs_at(seq).unwrap_or_default())
    };
    // An ended epoch's key posted it, so the copy's link stands for it.
    let record = |prefix: B256| StoredCheckpoint {
        root: B256::from(root.0),
        prefix,
        inputs: B256::from(inputs.0),
        stamp: u64::try_from(held.ts).unwrap(),
        signer: Address::from(signer().0),
        epoch: 0,
        ..StoredCheckpoint::absent()
    };
    let observed = |finalized: u64| Observed {
        at: block(30),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: Some((seq, root)),
        head: None,
        finalized: Some(block(finalized)),
    };
    let cfg = config(&dir);
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let chain = Storing {
        inner: Scripted {
            observed: observed(20),
            verdict: None,
            asked: Default::default(),
            events: vec![posted(seq, root, 25)],
        },
        stored: [(seq, record(B256::repeat_byte(0x77)))].into(),
    };
    let mut watcher = watcher(&cfg, &operator, chain, 0);
    watcher.scan.read(&watcher.chain, block(30), 1_000).await.unwrap();

    // Block 25 is not final at 20, and the record read then differs from the copy in its prefix.
    watcher.read_stored(&observed(20)).await;
    watcher.judge(&observed(20)).unwrap();
    let paged = alerts.try_recv().expect("a page for the record");
    assert_eq!((paged["alert"].as_str(), paged["field"].as_str()), ("watch_checkpoint_mismatch", "prefix"));
    assert_eq!(paged["seq"], seq.to_string());

    // A reorganisation replaces the posting with one whose record matches the copy, and block 25 becomes final.
    watcher.chain.stored.insert(seq, record(held.link.0.into()));
    for _ in 0..2 {
        watcher.read_stored(&observed(30)).await;
        watcher.judge(&observed(30)).unwrap();
    }
    let ended: Vec<_> = std::iter::from_fn(|| resolved.try_recv().ok()).collect();
    assert!(
        ended.iter().any(|alert| alert["alert_resolved"] == "watch_checkpoint_mismatch"
            && alert["seq"] == seq.to_string().as_str()
            && alert["field"] == "prefix"),
        "the page resolves once the replacement is read: {ended:?}"
    );
    assert!(watcher.matched.contains(&(seq, root)), "the replacement's record matches the copy");
}

// ── Helpers ──

/// `Scripted`, with a store that gives what a test sets at each seq, and the empty record elsewhere.
struct Storing {
    inner: Scripted,
    stored: BTreeMap<u64, StoredCheckpoint>,
}

impl WatchChain for Storing {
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
}
