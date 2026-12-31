//! A match the judge keeps for good stands on a record of the vault's checkpoint store that was read once the posting's
//! block was final. A record read earlier may belong to a posting that a reorganisation has since replaced at the same
//! seq and root with other fields, so the judge reads the record again before it keeps the match.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};

use alloy::primitives::{Address, B256};
use engine_core::types::AccountId;

use super::copy::{checkpoints, lines_after, open, signer};
use super::poll::{Scripted, block, config, posted, ticks, watcher};
use crate::checkpoints::store::StoredCheckpoint;
use crate::custody::{BlockRef, Observed, PostedCheckpoint};
use crate::log::Offset;
use crate::test_support::{capture_alerts_and_resolutions, scratch_dir};
use crate::watch::chain::{HeadVerdict, WatchChain};

/// A record read while the posting's block was not final, and kept because the replica's tip was then at the posting's
/// seq, is not the record a match is kept on once the block is final.
///
/// The copy ends at the posting's checkpoint, which is not a v3 entry. At the first poll, the store's record matches the
/// copy's prefix, inputs digest and timestamp, but the replica has not passed the seq. The judge therefore waits and
/// keeps the record. The replica then passes the seq, and a reorganisation replaces the posting with one whose prefix
/// differs. At the second poll the block is final, and the poll reads nothing new. The judge must not keep the match on
/// the old record. At the third poll, the replacement's record is read and paged.
#[tokio::test]
async fn a_match_is_kept_only_on_a_record_read_once_its_block_is_final() {
    let operator = scratch_dir("watch-final-read-operator");
    ticks(&operator, 14).await;
    let (seq, root) = checkpoints(&operator)[0];
    let copy = scratch_dir("watch-final-read-copy");
    std::fs::create_dir_all(&copy).unwrap();
    for file in std::fs::read_dir(&operator).unwrap().map(Result::unwrap).filter(|file| file.path().is_file()) {
        std::fs::copy(file.path(), copy.join(file.file_name())).unwrap();
    }
    crate::log::truncate_to_checkpoint(&copy, seq, &format!("{root:#x}")).unwrap();
    let (held, inputs) = {
        let opened = open(&copy);
        let replica = opened.replica();
        assert_eq!(replica.last_seq(), Some(seq), "the replica's tip is at the posting's seq");
        assert!(replica.verified_checkpoint(seq).is_none(), "the copy holds no v3 entry there");
        (replica.link_at(seq).expect("the link at the tip"), replica.inputs_at(seq).unwrap_or_default())
    };
    // An ended epoch's key posted it, so the copy's link stands for it once the replica has passed the seq.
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
    let cfg = config(&scratch_dir("watch-final-read-data"));
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let chain = Storing {
        inner: Scripted {
            observed: observed(20),
            verdict: None,
            asked: Default::default(),
            events: vec![posted(seq, root, 25)],
        },
        stored: [(seq, record(held.link.0.into()))].into(),
        reads: AtomicUsize::new(0),
    };
    let mut watcher = watcher(&cfg, &copy, chain, 0);
    watcher.scan.read(&watcher.chain, block(30), 1_000).await.unwrap();

    // Block 25 is not final at 20. The record matches, and the judge waits for the replica to pass the seq.
    watcher.read_stored(&observed(20)).await;
    watcher.judge(&observed(20)).unwrap();
    assert_eq!(watcher.chain.reads.load(Ordering::Relaxed), 1);
    assert_eq!(watcher.stored_final.get(&(seq, root)), Some(&20), "the record was read while block 25 was not final");
    assert!(watcher.stored.contains_key(&(seq, root)), "the judge keeps the record while it waits");
    assert!(!watcher.matched.contains(&(seq, root)));

    // The replica passes the seq, and a reorganisation replaces the posting with one whose prefix differs.
    let follower = watcher.following.follower().expect("following");
    follower.take_tail(Offset::start_of(seq), &lines_after(&operator, seq)).unwrap();
    assert!(follower.replica().last_seq() > Some(seq), "the replica has passed the seq");
    watcher.chain.stored.insert(seq, record(B256::repeat_byte(0x77)));

    // Block 25 is final at 30, and the poll reads no new record.
    watcher.read_stored(&observed(30)).await;
    assert_eq!(watcher.chain.reads.load(Ordering::Relaxed), 1, "the poll reads no new record");
    watcher.judge(&observed(30)).unwrap();
    assert!(
        !watcher.matched.contains(&(seq, root)),
        "a match is not kept on a record read before the posting's block was final"
    );

    // The next poll reads the replacement's record, whose prefix the copy does not hold.
    watcher.read_stored(&observed(30)).await;
    watcher.judge(&observed(30)).unwrap();
    let paged: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
    assert!(
        paged.iter().any(|alert| alert["alert"] == "watch_checkpoint_mismatch"
            && alert["seq"] == seq.to_string().as_str()
            && alert["field"] == "prefix"),
        "{paged:?}"
    );
    assert!(!watcher.matched.contains(&(seq, root)));
}

// ── Helpers ──

/// `Scripted`, with a store that gives what a test sets at each seq, and the empty record elsewhere. It counts the
/// records it reads.
struct Storing {
    inner: Scripted,
    stored: BTreeMap<u64, StoredCheckpoint>,
    reads: AtomicUsize,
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
        self.reads.fetch_add(1, Ordering::Relaxed);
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
