//! The worker's side of a checkpoint the vault refuses for good: it pages `checkpoint_superseded`, drops the refused
//! checkpoint and every one signed past it, those queued and those that arrive later, tells the sequencer, and posts
//! the next checkpoint, signed over the refused one's parent.

use std::time::Duration;

use tokio::sync::mpsc;

use super::poster;
use crate::checkpoints::Work;
use crate::log::CheckpointParent;
use crate::sequencer::Request;
use crate::tee::EnclaveKey;

#[tokio::test(start_paused = true)]
async fn a_superseded_checkpoint_and_those_past_it_are_dropped_and_the_next_over_its_parent_posts() {
    let (_guard, mut alerts) = crate::test_support::capture_alerts();
    let (poster, refused, key) = poster();
    *poster.chain.refuses.lock().unwrap() = Some(refused.checkpoint.seq);
    let past = over(&key, &refused, &refused, 6);
    let chain = poster.chain.clone();
    let (work_tx, work_rx) = mpsc::channel(8);
    let (tx, mut rx) = mpsc::channel(8);
    work_tx.send(refused.clone()).await.unwrap();
    work_tx.send(past.clone()).await.unwrap();
    let task = tokio::spawn(poster.run(work_rx, tx));
    let superseded = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            if let Request::CheckpointSuperseded { checkpoint: cp, .. } = rx.recv().await.expect("the worker runs") {
                break cp;
            }
        }
    })
    .await
    .expect("the worker supersedes the refused checkpoint");
    assert_eq!(superseded, refused.checkpoint, "the sequencer hears of the refused checkpoint");
    let alert = alerts.recv().await.unwrap();
    assert_eq!(alert.get("alert").map(String::as_str), Some("checkpoint_superseded"), "{alert:?}");
    assert_eq!(alert.get("superseded_seq").map(String::as_str), Some("5"), "{alert:?}");

    // Signed past the refused one before the sequencer heard of it: dropped as it arrives.
    work_tx.send(over(&key, &refused, &past, 7)).await.unwrap();
    // Signed over the refused one's parent: posted.
    let mut next = over(&key, &refused, &refused, 8);
    next.checkpoint.parent = refused.checkpoint.parent;
    let next = resigned(&key, next);
    work_tx.send(next.clone()).await.unwrap();
    let posted = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            if let Some(Request::CheckpointStatus { posted: Some(posted), .. }) = rx.recv().await {
                break posted;
            }
        }
    })
    .await
    .expect("the next checkpoint posts");
    assert_eq!(posted, next.checkpoint.seq);
    assert_eq!(*chain.posts.lock().unwrap(), 1, "only the next checkpoint was posted");
    drop(work_tx);
    task.await.unwrap().unwrap();
}

/// `template`'s work at `seq`, signed by `key` over `parent`'s checkpoint, with a root of its own.
pub(super) fn over(key: &EnclaveKey, template: &Work, parent: &Work, seq: u64) -> Work {
    let link = CheckpointParent {
        has_checkpoint: true,
        seq: parent.checkpoint.seq,
        root: parent.checkpoint.root.parse().unwrap(),
    };
    let mut work = template.clone();
    work.checkpoint.seq = seq;
    work.checkpoint.root = format!("0x{}", hex::encode([u8::try_from(seq).unwrap(); 32]));
    work.checkpoint.parent = Some(link);
    resigned(key, work)
}

/// `work` with its checkpoint signed again by `key` over its fields as they stand.
fn resigned(key: &EnclaveKey, mut work: Work) -> Work {
    let cp = &mut work.checkpoint;
    let domain = cp.domain.unwrap();
    let root: engine_core::eip712::B256 = cp.root.parse().unwrap();
    let parent = cp.parent.unwrap();
    cp.signature = key.sign_checkpoint_v2(domain.chain_id, &domain.vault.0, cp.seq, &root.0, parent).unwrap().ecdsa;
    work
}
