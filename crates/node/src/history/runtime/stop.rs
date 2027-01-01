//! This module stops the history owner. The owner stops on request or when its task is dropped.
//!
//! A drain asks the owner to handle every input before it and waits for the owner's answer. The forwarder sends the
//! drain as its last input, once the feed ends or a send fails.
//!
//! This module does not index the commands left at a stop. After the next start, the history owner
//! (`history::runtime`) or the node's start (`history::startup`) indexes them from the log.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, ensure};
use tokio::sync::{mpsc, oneshot};

use crate::history::runtime::{Input, Stopper};

/// A guard that stops the owner when the guard is dropped, as when the task that holds the guard is cancelled. Dropping
/// it wakes an idle owner. When the queue is full, the send fails, but a full queue already guarantees that the owner
/// will wake.
pub(super) struct Stop {
    pub input: mpsc::Sender<Input>,
    pub stopped: Arc<AtomicBool>,
}

impl Drop for Stop {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        let _ = self.input.try_send(Input::Stop);
    }
}

impl Stopper {
    /// Stops the owner at its next check, which falls between two inputs or two updates, or in a repair's rebuild.
    /// After a stop between inputs or updates, `History::run` returns without an error. A stop in a repair's rebuild
    /// makes the repair fail, and `History::run` then returns the repair's error.
    pub(crate) fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        let _ = self.input.try_send(Input::Stop);
    }

    /// Returns a stopper connected to no owner, and the flag that `stop` sets.
    #[cfg(test)]
    pub(crate) fn detached() -> (Self, Arc<AtomicBool>) {
        let stopped = Arc::new(AtomicBool::new(false));
        (Self { input: mpsc::channel(1).0, stopped: stopped.clone() }, stopped)
    }
}

/// Asks the owner to handle the rest of its input, and waits for the owner to answer. A requested stop may end the
/// owner before it answers, which is not a failure. When the owner's queue is already closed, the drain cannot be
/// sent, and the function returns without an error.
/// Error cases:
/// - the drain reached the owner's queue, and the owner ended without a requested stop before it answered
pub(super) async fn drain(input: &mpsc::Sender<Input>, stopped: &AtomicBool) -> Result<()> {
    let (drained, done) = oneshot::channel();
    if input.send(Input::Drain(drained)).await.is_ok() && done.await.is_err() {
        ensure!(stopped.load(Ordering::Acquire), "history owner stopped before draining its physical input");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A drain waits for the owner's answer. The drain fails when the owner ends without a requested stop before it
    /// answers. It does not fail when a requested stop ended the owner. When the owner is already gone, there is
    /// nothing to drain.
    #[tokio::test]
    async fn a_drain_left_unanswered_by_a_requested_stop_is_no_failure() {
        let stopped = AtomicBool::new(false);
        let (input, mut owner) = mpsc::channel(1);
        let answering = tokio::spawn(async move {
            let Some(Input::Drain(done)) = owner.recv().await else { panic!("the owner was not asked to drain") };
            done.send(()).unwrap();
        });
        drain(&input, &stopped).await.expect("an answered drain");
        answering.await.unwrap();

        let (input, mut owner) = mpsc::channel(1);
        let ending = tokio::spawn(async move { drop(owner.recv().await) });
        let failed = drain(&input, &stopped).await.expect_err("an owner that ended unasked");
        assert!(format!("{failed:#}").contains("before draining"), "{failed:#}");
        ending.await.unwrap();

        stopped.store(true, Ordering::Release);
        let (input, mut owner) = mpsc::channel(1);
        let ending = tokio::spawn(async move { drop(owner.recv().await) });
        drain(&input, &stopped).await.expect("a drain a requested stop left unanswered");
        ending.await.unwrap();

        stopped.store(false, Ordering::Release);
        let (input, owner) = mpsc::channel::<Input>(1);
        drop(owner);
        drain(&input, &stopped).await.expect("no owner left to drain");
    }
}
