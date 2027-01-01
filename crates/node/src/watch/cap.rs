//! The task that reads the checkpoint store's interval cap for the watcher, until a read succeeds.

use std::time::Duration;

use anyhow::Context;
use engine_core::types::AccountId;
use tokio::time::sleep;
use tracing::warn;

/// The poll, the third, from which Warning `watch_store_cap_unread` pages while the store's interval cap is unread. A
/// read that a provider takes a poll or two to answer pages nothing, as for the watcher's other reads that page after
/// three polls.
pub(super) const CAP_UNREAD_POLLS: u32 = 3;

/// How long the task reading the store's interval cap waits after a failed read before it reads again.
const CAP_RETRY: Duration = Duration::from_secs(10);

/// Returns the receiver of the interval cap of the checkpoint store of the vault at `vault`. A task of its own reads
/// the cap through the custody quorum until a read succeeds. The receiver gets `None` for a store with no cap. A
/// quorum that cannot be built logs why, and the cap is never read.
pub(super) fn read_cap(
    custody: &crate::config::CustodySection,
    vault: AccountId,
) -> tokio::sync::oneshot::Receiver<Option<u64>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let built = custody.evm.as_ref().context("the watcher needs [custody.evm]").and_then(|evm| {
        let quorum = crate::custody::ContractQuorum::connect(custody, "checkpoint_store_cap")?;
        Ok((quorum, (custody.chain_id, evm.usdc)))
    });
    let (quorum, configured) = match built {
        Ok(built) => built,
        Err(e) => {
            warn!("the checkpoint store's interval cap cannot be read: {e:#}");
            return rx;
        }
    };
    let store = crate::checkpoints::store::address(vault);
    tokio::spawn(async move {
        loop {
            match crate::custody::store_cap::read_on(quorum.quorum(), store, configured).await {
                Ok(cap) => {
                    let _ = tx.send(cap);
                    return;
                }
                Err(e) => {
                    tracing::debug!("reading the checkpoint store's interval cap again: {e:#}");
                    sleep(CAP_RETRY).await;
                }
            }
        }
    });
    rx
}
