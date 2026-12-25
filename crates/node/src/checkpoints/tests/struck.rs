//! A worker whose key a strike retired, once the strike's promotion has installed the next key.

use std::time::Duration;

use engine_core::types::AccountId;
use tokio::sync::mpsc;

use super::poster;

/// A worker whose key a strike retired posts nothing, and no conflict stops it, though the vault's signer is the next
/// key, as the promotion in the strike's transaction leaves it: the frozen node stays up, answering reads.
#[tokio::test(start_paused = true)]
async fn a_struck_worker_posts_nothing_and_no_conflict_stops_it() {
    let (poster, work, _key) = poster();
    poster.chain.state.lock().unwrap().signer = AccountId([9; 20]);
    poster.struck.freeze();
    let posts = poster.chain.posts.clone();
    let (work_tx, work_rx) = mpsc::channel(4);
    let (tx, _rx) = mpsc::channel(4);
    work_tx.send(work).await.unwrap();
    let task = tokio::spawn(poster.run(work_rx, tx));
    for _ in 0..50 {
        tokio::time::advance(Duration::from_millis(10)).await;
        tokio::task::yield_now().await;
    }
    assert!(!task.is_finished(), "no conflict stops the struck worker");
    assert_eq!(*posts.lock().unwrap(), 0);
    drop(work_tx);
    task.await.unwrap().unwrap();
}
