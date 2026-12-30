//! This test checks a member's catch-up beside the sequencer. The marks task keeps receiving live samples while its
//! blocking thread merges what the replica folded, so the sequencer's queue drops none.

use std::collections::BTreeMap;

use engine_core::Fixed;
use tokio::sync::mpsc;
use tokio::time::timeout;

use crate::history::marks::fold::MarkFold;
use crate::history::marks::run;
use crate::history::marks::store::Store;
use crate::history::marks::{Report, Resolution, Retentions};
use crate::test_support::scratch_dir;

/// The longest that the test waits for the catch-up to end after it has sent its first `2 * run::QUEUE` samples, 600
/// seconds. The test treats a catch-up that has not ended by then as one that never ends, and fails. The sends before
/// that wait have no limit of their own.
const HANG: std::time::Duration = std::time::Duration::from_secs(600);

/// While the catch-up merges a day of one-second marks in four markets, the test sends more than `run::QUEUE` of the
/// sequencer's live samples to the task. The queue holds only `run::QUEUE` samples, so the task must receive some of
/// them from it during the merge. While the backlog is written after the catch-up, the task receives every later
/// sample. No sample is dropped, and every sample is written.
///
/// Once the queue holds `run::QUEUE` samples, the sender sends only as the task receives samples from the queue.
/// The test models a sequencer whose rate stays below what its disk writes. A sender that outpaced a slow disk would
/// drop samples by design, as `run` describes. Those drops would happen whatever `run::caught_up` does. That
/// function merges the catch-up while the task receives live samples.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_catch_up_drops_no_live_sample_while_it_merges_a_large_fold() {
    // One-second buckets stay for ten days, so however many samples a run sends, none expires.
    let retentions = Retentions { s1: 10 * 86_400_000, ..Retentions::defaults() };
    let store = Store::open_in(&scratch_dir("marks-catch-up"), retentions, [0x42; 32]).unwrap();
    store.defer();
    let reader = store.reader();
    let base = 1_792_489_800_000;
    let mut fold = MarkFold::new(retentions);
    for market in 1..=4 {
        for second in 0..86_400 {
            fold.sample(market, base + second * 1_000, mark(second));
        }
    }
    let (tx, rx) = mpsc::channel(run::QUEUE);
    let live = run::Live::new(rx);
    let catch_up = run::CatchUp { prior: None, folded: Some(fold) };
    let (sequencer, _requests) = mpsc::channel(1);
    let task = tokio::spawn(run::run(
        store,
        sequencer.downgrade(),
        None,
        (BTreeMap::new(), Default::default()),
        live,
        catch_up,
    ));
    // Send twice the queue's size of samples, counting those sent while the merge runs. Twice the queue's size more
    // follow once the merge has ended.
    let (mut sent, mut while_catching_up) = (0_i64, 0);
    while sent < 2 * run::QUEUE as i64 {
        // Once the queue holds `run::QUEUE` samples, a free slot means that the task has received one. From then on,
        // a send stuck behind a task that receives none ends only once the merge has ended. That send is then not
        // counted as sent during the merge.
        let slot = tx.reserve().await.expect("the task takes samples");
        while_catching_up += i64::from(!reader.ready());
        slot.send(Report::Sample((5, base + 86_400_000 + sent * 1_000, mark(sent))));
        sent += 1;
    }
    assert!(
        while_catching_up > run::QUEUE as i64,
        "the task took no more than the queue while merging: {while_catching_up}"
    );
    // The merge takes as long as the disk needs, so the test waits for the catch-up to end. The wait stops at `HANG`,
    // and a catch-up that is still running then fails the test, whether or not it would end.
    let ended = async {
        while !reader.ready() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    };
    timeout(HANG, ended).await.expect("the catch-up ended");
    for _ in 0..2 * run::QUEUE {
        let sample = Report::Sample((5, base + 86_400_000 + sent * 1_000, mark(sent)));
        tx.send(sample).await.expect("the task takes samples");
        sent += 1;
    }
    drop(tx);
    task.await.unwrap().unwrap();
    assert!(reader.ready(), "the catch-up never finished");
    let limit = usize::try_from(sent).unwrap() + 1;
    let live = reader.page(5, Resolution::S1, i64::MIN, i64::MAX, limit, limit).await.unwrap();
    assert_eq!(live.entries.len() as i64, sent, "a live sample was not written");
    let folded = reader.page(1, Resolution::M1, i64::MIN, i64::MAX, 2_000, 2_000).await.unwrap();
    assert_eq!(folded.entries.len(), 1_440, "the fold was not merged whole");
}

/// Returns a mark that moves with `i`.
fn mark(i: i64) -> Fixed {
    Fixed::from_int(67_000 + i % 100)
}
