//! A checkpoint the sequencer signs before it hears that another is final: a fallback link over the checkpoint before
//! the final one reaches the worker after it dropped the fallback chain, and is dropped as it arrives, while a link a
//! chain from the final checkpoint reaches, whose parent differs from the vault's latest, is still a conflict.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;

use super::supersede::over;
use super::{Chain, poster};
use crate::checkpoints::Work;
use crate::sequencer::Request;

/// The anchor A is final and P, over it, is posted and final. Only then does the fallback link F over A arrive, signed
/// before the sequencer heard of P's finality: the worker drops it and posts L, signed over P.
#[tokio::test(start_paused = true)]
async fn a_fallback_link_that_arrives_after_its_main_checkpoint_is_final_is_dropped() {
    let (poster, anchor, key) = poster();
    let p = over(&key, &anchor, &anchor, 6);
    let (work_tx, work_rx) = mpsc::channel(8);
    let (tx, mut rx) = mpsc::channel(64);
    let chain = poster.chain.clone();
    let task = tokio::spawn(poster.run(work_rx, tx));
    work_tx.send(anchor.clone()).await.unwrap();
    work_tx.send(p.clone()).await.unwrap();
    assert_eq!(posted(&mut rx, p.checkpoint.seq).await, p.checkpoint.seq, "P is final");
    work_tx.send(over(&key, &anchor, &anchor, 8)).await.unwrap();
    let l = over(&key, &anchor, &p, 9);
    work_tx.send(l.clone()).await.unwrap();
    let Some(seq) = reported(&mut rx, l.checkpoint.seq).await else {
        panic!("the worker stopped: {:?}", task.await.unwrap());
    };
    assert_eq!(seq, l.checkpoint.seq, "L posts over P");
    assert_eq!(*chain.posts.lock().unwrap(), 3, "the anchor, P and L; never the fallback link");
    drop(work_tx);
    task.await.unwrap().unwrap();
}

/// The anchor A and P, over it, are final, and the vault's latest checkpoint is another history's, past P: a link over
/// P, which the chain from P reaches, cannot follow it, and the worker stops on the conflict.
#[tokio::test(start_paused = true)]
async fn a_link_a_chain_from_the_final_checkpoint_reaches_still_conflicts() {
    let (_guard, mut alerts) = crate::test_support::capture_alerts();
    let (mut poster, anchor, key) = poster();
    let finalized = Arc::new(Mutex::new(poster.chain.state.lock().unwrap().clone()));
    poster.chain.finalized = Some(finalized.clone());
    let p = over(&key, &anchor, &anchor, 6);
    let (work_tx, work_rx) = mpsc::channel(8);
    let (tx, mut rx) = mpsc::channel(64);
    let chain = poster.chain.clone();
    let task = tokio::spawn(poster.run(work_rx, tx));
    for work in [&anchor, &p] {
        work_tx.send(work.clone()).await.unwrap();
        finalize(&chain, &finalized, work).await;
    }
    assert_eq!(posted(&mut rx, p.checkpoint.seq).await, p.checkpoint.seq, "P is final");
    chain.state.lock().unwrap().checkpoint = Some((7, format!("0x{}", hex::encode([0xee; 32]))));
    work_tx.send(over(&key, &anchor, &p, 8)).await.unwrap();
    let stopped = tokio::time::timeout(Duration::from_secs(60), task).await.expect("the worker stops").unwrap();
    let error = format!("{:#}", stopped.expect_err("a conflict"));
    assert!(error.contains("signed parent differs from the latest vault checkpoint"), "{error}");
    let conflict = std::iter::from_fn(|| alerts.try_recv().ok())
        .any(|alert| alert.get("alert").map(String::as_str) == Some("checkpoint_conflict"));
    assert!(conflict, "the worker pages checkpoint_conflict");
}

/// The seq of the first finalized checkpoint the worker reports at or past `seq`.
async fn posted(rx: &mut mpsc::Receiver<Request>, seq: u64) -> u64 {
    reported(rx, seq).await.expect("the worker runs")
}

/// `posted`, or `None` once the worker has stopped.
async fn reported(rx: &mut mpsc::Receiver<Request>, seq: u64) -> Option<u64> {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            match rx.recv().await? {
                Request::CheckpointStatus { posted: Some(posted), .. } if posted >= seq => break Some(posted),
                _ => {}
            }
        }
    })
    .await
    .expect("the worker reports the checkpoint final")
}

/// Makes `work` final once the vault's latest view holds it.
async fn finalize(chain: &Chain, finalized: &Mutex<crate::checkpoints::VaultState>, work: &Work) {
    let posted = Some((work.checkpoint.seq, work.checkpoint.root.clone()));
    tokio::time::timeout(Duration::from_secs(60), async {
        while chain.state.lock().unwrap().checkpoint != posted {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the worker posts the checkpoint");
    *finalized.lock().unwrap() = chain.state.lock().unwrap().clone();
}
