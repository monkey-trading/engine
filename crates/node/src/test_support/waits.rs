//! Waits a test bounds: a dropped read's blocking work, work on a loaded runner, and trusted time kept fresh.

use std::time::Duration;

use futures_util::FutureExt;
use tokio::sync::{Semaphore, mpsc};
use tokio::time::timeout;

use crate::sequencer::Request;
use crate::test_support::trusted_now;

/// Polls `read` once, so that it takes one of `permits` and starts blocking work that cannot finish
/// yet, then drops it: the blocking work must keep the permit until `release` lets it end. It
/// releases before asserting, so a failure never leaves the work blocked.
pub async fn assert_a_dropped_read_keeps_its_permit(permits: &Semaphore, read: impl Future, release: impl FnOnce()) {
    let free = permits.available_permits();
    let mut read = Box::pin(read);
    let waiting = (&mut read).now_or_never().is_none();
    drop(read);
    let held = free - permits.available_permits();
    release();
    assert!(waiting, "the read waits on its blocking work");
    assert_eq!(held, 1, "the blocking work still holds the permit");
    let every = u32::try_from(free).expect("few permits");
    let back = timeout(Duration::from_secs(10), permits.acquire_many(every)).await;
    drop(back.expect("the permit comes back once the work ends").expect("the semaphore is open"));
}

/// How long a test waits for work that finishes in seconds on an idle machine. A wait ends the
/// moment its condition holds, so the ceiling only bounds a hang on a loaded runner.
pub const LOADED_WAIT: Duration = Duration::from_secs(180);
/// The vault's exit period, claim window and deposit staleness, in seconds, for local scenarios
/// that do not exercise the exit: thirty days each, longer than any of them waits.
pub const DEV_EXIT_SCHEDULE: (u64, u64, u64) = (2_592_000, 2_592_000, 2_592_000);

/// Awaits `condition` for up to `LOADED_WAIT`, panicking with `what` it waited for on a miss.
pub async fn wait_for<T>(what: &str, condition: impl Future<Output = T>) -> T {
    timeout(LOADED_WAIT, condition).await.unwrap_or_else(|_| panic!("gave up after {LOADED_WAIT:?} waiting for {what}"))
}

/// Hands the sequencer a fresh system-clock time sample every second until it stops, so a test that
/// outlasts the sequencer's no-sample grace on a loaded machine is not refused its stamps. It holds
/// only a weak sender, so it never keeps the sequencer's queue open.
pub async fn keep_time_fresh(tx: mpsc::WeakSender<Request>) {
    let mut every = tokio::time::interval(Duration::from_secs(1));
    loop {
        every.tick().await;
        let Some(tx) = tx.upgrade() else { return };
        if tx.send(Request::TimeSample(trusted_now())).await.is_err() {
            return;
        }
    }
}
