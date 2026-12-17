//! The worker reads the times of the checkpoints the sequencer names at each finalized block it observes, a
//! bounded number a read, and hands the sequencer those the store holds.

use super::*;
use crate::checkpoints::{TIMES_PER_READ, TimesRegistry};

/// Waits for the worker's next times, past any status it sends first.
async fn next_times(status_rx: &mut mpsc::Receiver<Request>) -> Vec<CheckpointTimes> {
    loop {
        if let Request::CheckpointTimes(times) = status_rx.recv().await.expect("the worker runs") {
            return times;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn the_worker_reads_the_named_checkpoints_times_at_its_finalized_block() {
    let (poster, work) = fixture();
    let chain = poster.chain.clone();
    let held = CheckpointTimes { seq: 5, payable_from: 1_800_003_600, uncapped_from: 1_800_086_400 };
    chain.times.lock().unwrap().insert(5, held);
    let wanted: TimesRegistry = Default::default();
    // More than one read takes, among them one the store holds no checkpoint at.
    wanted.lock().unwrap().extend((5..).take(TIMES_PER_READ + 3));
    let (work_tx, work_rx) = mpsc::channel(4);
    let (status_tx, mut status_rx) = mpsc::channel(8);
    work_tx.send(work).await.unwrap();
    let task =
        tokio::spawn(poster.run_with_approvals(work_rx, status_tx, Vec::new(), Default::default(), wanted.clone()));
    assert_eq!(next_times(&mut status_rx).await, [held]);
    let (block, seqs) = chain.time_reads.lock().unwrap()[0].clone();
    assert_eq!(block, B256::repeat_byte(*chain.blocks.lock().unwrap()), "read at the observation's block");
    assert_eq!(seqs, (5..).take(TIMES_PER_READ).collect::<Vec<_>>(), "the first of them, a bounded number");
    drop(work_tx);
    while status_rx.recv().await.is_some() {}
    task.await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn with_nothing_named_the_worker_reads_no_times() {
    let (poster, work) = fixture();
    let chain = poster.chain.clone();
    let (work_tx, work_rx) = mpsc::channel(4);
    let (status_tx, mut status_rx) = mpsc::channel(8);
    work_tx.send(work).await.unwrap();
    let task =
        tokio::spawn(poster.run_with_approvals(work_rx, status_tx, Vec::new(), Default::default(), Default::default()));
    for _ in 0..3 {
        let status = status_rx.recv().await.unwrap();
        assert!(!matches!(status, Request::CheckpointTimes(_)), "nothing named, nothing sent");
    }
    assert!(chain.time_reads.lock().unwrap().is_empty());
    drop(work_tx);
    while status_rx.recv().await.is_some() {}
    task.await.unwrap().unwrap();
}
