//! The worker reads the times of the checkpoints the sequencer names at each finalized block it observes, a
//! bounded number a read, and hands the sequencer those the store holds; a failed read leaves them to the next block.

use super::*;
use crate::checkpoints::{LatestCheckpoint, TIMES_PER_READ, TimesRegistry};
use crate::trusted_time::tests::logs::Logs;

/// How many lines `logs` holds at `level` that contain `text`.
fn lines_at(logs: &Logs, level: &str, text: &str) -> usize {
    logs.text().lines().filter(|line| line.contains(&format!(" {level} ")) && line.contains(text)).count()
}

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

#[tokio::test(start_paused = true)]
async fn failed_times_reads_send_nothing_warn_once_and_the_next_finalized_block_reads_them_again() {
    let (logs, _guard) = Logs::capture();
    let (poster, work) = fixture();
    let chain = poster.chain.clone();
    let held = CheckpointTimes { seq: 5, payable_from: 1_800_003_600, uncapped_from: 1_800_086_400 };
    chain.times.lock().unwrap().insert(5, held);
    *chain.times_fail.lock().unwrap() = 2;
    let wanted: TimesRegistry = Default::default();
    wanted.lock().unwrap().insert(5);
    let (work_tx, work_rx) = mpsc::channel(4);
    let (status_tx, mut status_rx) = mpsc::channel(8);
    work_tx.send(work).await.unwrap();
    let task =
        tokio::spawn(poster.run_with_approvals(work_rx, status_tx, Vec::new(), Default::default(), wanted.clone()));
    assert_eq!(next_times(&mut status_rx).await, [held], "the worker keeps running and reads them again");
    let reads = chain.time_reads.lock().unwrap().clone();
    assert_eq!(reads.len(), 3, "two failed reads and the one after them");
    assert!(reads.windows(2).all(|pair| pair[0].0 != pair[1].0), "each at its own finalized block");
    assert_eq!(*wanted.lock().unwrap(), [5].into(), "the worker leaves the registry to the sequencer");
    assert_eq!(lines_at(&logs, "WARN", "checkpoint times cannot be read"), 1, "{}", logs.text());
    assert_eq!(lines_at(&logs, "DEBUG", "checkpoint times are read again at the next finalized block"), 1);
    assert_eq!(lines_at(&logs, "INFO", "checkpoint times are read from the vault's checkpoint store again"), 1);
    drop(work_tx);
    while status_rx.recv().await.is_some() {}
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_claimable_checkpoint_whose_window_cannot_be_read_names_no_time_and_warns_once() {
    let (logs, _guard) = Logs::capture();
    let (poster, _) = fixture();
    let held = CheckpointTimes { seq: 5, payable_from: 1_800_003_600, uncapped_from: 1_800_086_400 };
    poster.chain.times.lock().unwrap().insert(5, held);
    *poster.chain.window_fail.lock().unwrap() = 2;
    let unread = LatestCheckpoint { seq: 5, claimable: true, payable_from: None, exit_seq: None, past_window: None };
    assert_eq!(poster.vault_checkpoint().await, Some(unread), "still claimable, with no time");
    assert_eq!(poster.vault_checkpoint().await, Some(unread));
    let read = LatestCheckpoint { payable_from: Some(1_800_003_600), ..unread };
    assert_eq!(poster.vault_checkpoint().await, Some(read));
    assert_eq!(poster.vault_checkpoint().await, Some(read));
    assert_eq!(lines_at(&logs, "WARN", "challenge window cannot be read"), 1, "{}", logs.text());
    assert_eq!(lines_at(&logs, "DEBUG", "challenge window could not be read"), 1);
    assert_eq!(lines_at(&logs, "INFO", "challenge window is read again"), 1, "its recovery once");
}

#[tokio::test]
async fn the_latest_checkpoint_names_the_exits_checkpoint_and_a_failed_read_names_none_while_the_rest_stands() {
    let (poster, _) = fixture();
    let held = CheckpointTimes { seq: 5, payable_from: 1_800_003_600, uncapped_from: 1_800_086_400 };
    poster.chain.times.lock().unwrap().insert(5, held);
    let exit_of = |latest: Option<LatestCheckpoint>| latest.expect("a checkpoint is posted").exit_seq;
    // None past its window yet, then one named, then the read failing, which leaves the rest of the answer standing.
    assert_eq!(exit_of(poster.vault_checkpoint().await), None);
    *poster.chain.exit_checkpoint.lock().unwrap() = Some(3);
    assert_eq!(exit_of(poster.vault_checkpoint().await), Some(3));
    *poster.chain.exit_fail.lock().unwrap() = true;
    let failed = poster.vault_checkpoint().await.expect("the checkpoint still reads");
    assert_eq!((failed.exit_seq, failed.seq, failed.claimable), (None, 5, true));
}

/// The latest checkpoint names the newest one past its window that a claim can prove against, with when its window
/// ended; a window the store cannot be read for, or an epoch no claim can prove against, leaves it out while the rest stands.
#[tokio::test]
async fn the_latest_checkpoint_names_the_newest_one_past_its_window_and_when_it_ended() {
    let times = |poster: &crate::checkpoints::Poster<Chain>| {
        let at = |seq, payable_from| CheckpointTimes { seq, payable_from, uncapped_from: payable_from + 86_400 };
        poster.chain.times.lock().unwrap().insert(5, at(5, 1_800_003_600));
        poster.chain.times.lock().unwrap().insert(3, at(3, 1_799_999_000));
        *poster.chain.exit_checkpoint.lock().unwrap() = Some(3);
    };
    let (poster, _) = fixture();
    times(&poster);
    let latest = poster.vault_checkpoint().await.expect("a checkpoint is posted");
    assert_eq!((latest.seq, latest.claimable, latest.past_window), (5, true, Some((3, 1_799_999_000))));

    // The store's time for that checkpoint cannot be read: no past window, and the rest of the answer stands.
    let (poster, _) = fixture();
    times(&poster);
    poster.chain.times.lock().unwrap().remove(&3);
    let latest = poster.vault_checkpoint().await.expect("a checkpoint is posted");
    assert_eq!((latest.past_window, latest.payable_from), (None, Some(1_800_003_600)));

    // The checkpoint is another signer epoch's, so no claim can prove against it: none past its window is offered,
    // and the latest, which is the current epoch's, is still claimable.
    let (poster, _) = fixture();
    times(&poster);
    poster.chain.claims_closed.lock().unwrap().push(3);
    let latest = poster.vault_checkpoint().await.expect("a checkpoint is posted");
    assert_eq!((latest.claimable, latest.past_window), (true, None));
}
