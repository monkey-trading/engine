//! The watcher's read of the checkpoint store's interval cap. A task of its own reads the cap until a read succeeds,
//! so a slow provider holds up no poll, and `CapRead` hands the answer to the poll loop and pages while it is missing.

use std::future::Future;
use std::time::Duration;

use anyhow::Context;
use engine_core::types::AccountId;
use tokio::sync::oneshot;
use tokio::time::sleep;
use tracing::{info, warn};

/// The poll, the third, from which Warning `watch_store_cap_unread` pages while the store's interval cap is unread. A
/// read that a provider takes a poll or two to answer pages nothing, as for the watcher's other reads that page after
/// three polls.
const CAP_UNREAD_POLLS: u32 = 3;

/// How long the task reading the store's interval cap waits after a failed read before it reads again.
const CAP_RETRY: Duration = Duration::from_secs(10);

/// The poll loop's end of the cap's read: the receiver of the task's answer and the count of polls that found none.
pub(super) struct CapRead {
    answer: oneshot::Receiver<Option<u64>>,
    unread_polls: u32,
}

impl CapRead {
    /// Starts counting polls for the answer that `answer` will carry.
    pub(super) fn new(answer: oneshot::Receiver<Option<u64>>) -> Self {
        Self { answer, unread_polls: 0 }
    }

    /// One poll's look at the read. Returns the store's cap once the task has read it, which is `Some(None)` for a
    /// store with no cap, and `None` while it has not. Pages Warning `watch_store_cap_unread` at the third poll without
    /// an answer, and resolves it when the answer comes after the page.
    pub(super) fn poll(&mut self) -> Option<Option<u64>> {
        match self.answer.try_recv() {
            Ok(read) => {
                if self.unread_polls >= CAP_UNREAD_POLLS {
                    info!(alert_resolved = "watch_store_cap_unread", "the checkpoint store's interval cap is read");
                }
                Some(read)
            }
            Err(_) => {
                self.unread_polls += 1;
                if self.unread_polls == CAP_UNREAD_POLLS {
                    warn!(
                        alert = "watch_store_cap_unread",
                        "the checkpoint store's interval cap is not read yet: a rebuilt link is judged only on a \
                         replay of the copy, and a posting at any passed seq waits for a link"
                    );
                }
                None
            }
        }
    }
}

/// Returns the receiver of the interval cap of the checkpoint store of the vault at `vault`. A task of its own reads
/// the cap through the custody quorum until a read succeeds. The receiver gets `None` for a store with no cap. A
/// quorum that cannot be built logs why, and the cap is never read.
pub(super) fn read_from_custody(
    custody: &crate::config::CustodySection,
    vault: AccountId,
) -> oneshot::Receiver<Option<u64>> {
    let built = custody.evm.as_ref().context("the watcher needs [custody.evm]").and_then(|evm| {
        let quorum = crate::custody::ContractQuorum::connect(custody, "checkpoint_store_cap")?;
        Ok((quorum, (custody.chain_id, evm.usdc)))
    });
    match built {
        Ok((quorum, configured)) => {
            let store = crate::checkpoints::store::address(vault);
            let quorum = std::sync::Arc::new(quorum);
            spawn_reader(
                move || {
                    let quorum = quorum.clone();
                    async move { crate::custody::store_cap::read_on(quorum.quorum(), store, configured).await }
                },
                CAP_RETRY,
            )
        }
        Err(e) => {
            warn!("the checkpoint store's interval cap cannot be read: {e:#}");
            oneshot::channel().1
        }
    }
}

/// Runs `read` on a task of its own until it succeeds, waiting `retry` after each failure, and sends its answer.
pub(super) fn spawn_reader<F, Fut>(mut read: F, retry: Duration) -> oneshot::Receiver<Option<u64>>
where
    F: FnMut() -> Fut + Send + 'static,
    Fut: Future<Output = anyhow::Result<Option<u64>>> + Send,
{
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        loop {
            match read().await {
                Ok(cap) => {
                    let _ = tx.send(cap);
                    return;
                }
                Err(e) => {
                    tracing::debug!("reading the checkpoint store's interval cap again: {e:#}");
                    sleep(retry).await;
                }
            }
        }
    });
    rx
}
