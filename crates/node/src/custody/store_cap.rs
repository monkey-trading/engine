//! The interval cap of the vault's checkpoint store (`CheckpointStore.maxInterval`), read through the custody quorum
//! at a final block. A store deployed before the cap has no such function: the providers agreeing that the call
//! reverts there reads as no cap, and nothing else does. A read that fails, times out or finds no agreement is tried
//! again.

use std::future::Future;
use std::time::Duration;

use alloy::primitives::Address;
use alloy::sol_types::SolCall;
use anyhow::{Context, ensure};
use engine_core::types::AccountId;
use tracing::debug;

use crate::checkpoints::store::maxIntervalCall;
use crate::config::{CustodySection, NodeConfig};
use crate::custody::evm::VaultReader;
use crate::custody::{ContractQuorum, Quorum, read_final_on};

/// The interval cap of the checkpoint store of the vault at `vault`, read until a read succeeds, `retry` apart, for at
/// most `within`: `None` for a store with no cap.
/// Error cases:
/// - EVM custody without `[custody.evm]`, or the quorum cannot be built
/// - no read succeeds within `within`
pub(crate) async fn read(
    custody: &CustodySection,
    vault: AccountId,
    (retry, within): (Duration, Duration),
) -> anyhow::Result<Option<u64>> {
    let evm = custody.evm.as_ref().context("custody.provider = \"evm\" needs [custody.evm]")?;
    let quorum = ContractQuorum::connect(custody, "checkpoint_store_cap")?;
    let store = crate::checkpoints::store::address(vault);
    let configured = (custody.chain_id, evm.usdc);
    retrying(|| read_on(quorum.quorum(), store, configured), retry, within).await
}

/// `read`, retried `[checkpoints]`' retry interval apart within `[custody.evm]`'s finality budget, as a node's start
/// reads it.
/// Error cases:
/// - `cfg` names no `[checkpoints]` or `[custody.evm]`, or as `read`
pub(crate) async fn read_configured(cfg: &NodeConfig, vault: AccountId) -> anyhow::Result<Option<u64>> {
    let checkpoints = cfg.checkpoints.as_ref().context("reading the store's interval cap needs [checkpoints]")?;
    let evm = cfg.custody.evm.as_ref().context("reading the store's interval cap needs [custody.evm]")?;
    read(&cfg.custody, vault, (checkpoints.retry_interval, evm.finality_stalled_after)).await
}

/// A read of the store's interval cap that owns what it reads through, for a task that outlives the config:
/// `read_configured` as a value.
pub(crate) struct CapReader {
    quorum: ContractQuorum,
    store: Address,
    configured: (u64, Address),
    terms: (Duration, Duration),
}

impl CapReader {
    /// A reader of the cap of the store of the vault at `vault`, over `cfg`'s custody quorum, with `read_configured`'s
    /// retry terms.
    /// Error cases:
    /// - as `read_configured`, without the read itself
    pub(crate) fn configured(cfg: &NodeConfig, vault: AccountId) -> anyhow::Result<Self> {
        let checkpoints = cfg.checkpoints.as_ref().context("reading the store's interval cap needs [checkpoints]")?;
        let evm = cfg.custody.evm.as_ref().context("reading the store's interval cap needs [custody.evm]")?;
        Ok(Self {
            quorum: ContractQuorum::connect(&cfg.custody, "checkpoint_store_cap")?,
            store: crate::checkpoints::store::address(vault),
            configured: (cfg.custody.chain_id, evm.usdc),
            terms: (checkpoints.retry_interval, evm.finality_stalled_after),
        })
    }

    /// The cap, as `read` reads it.
    /// Error cases:
    /// - no read succeeds within the finality budget
    pub(crate) async fn read(&self) -> anyhow::Result<Option<u64>> {
        retrying(|| read_on(self.quorum.quorum(), self.store, self.configured), self.terms.0, self.terms.1).await
    }
}

/// `read` once, over `quorum`, whose providers must serve chain `chain_id` and the vault token `token`, at its final
/// block: the cap of the store at `store`, or `None` when a strict majority agrees the call reverts.
/// Error cases:
/// - the providers lack an identity, finality, header or call quorum, serve another chain or token, or name no final
///   block
/// - the agreed answer does not decode as a cap
pub(crate) async fn read_on<R: VaultReader + Sync>(
    quorum: &Quorum<R>,
    store: Address,
    (chain_id, token): (u64, Address),
) -> anyhow::Result<Option<u64>> {
    let admit = |identity: &crate::custody::evm::VaultIdentity| {
        ensure!(
            (identity.chain_id, identity.token) == (chain_id, Some(token)),
            "the providers serve chain {} and token {:?}, not the configured chain {chain_id} and token {token}",
            identity.chain_id,
            identity.token
        );
        Ok(())
    };
    let (block, _, _) = read_final_on(quorum, admit, |_| Vec::new()).await.context("reading the final block")?;
    let call = maxIntervalCall {}.abi_encode().into();
    let answer = quorum
        .call_or_revert_as("checkpoint_store_max_interval", block, store, call)
        .await
        .context("reading the checkpoint store's interval cap")?;
    answer
        .map(|answer| maxIntervalCall::abi_decode_returns(&answer).context("decoding the store's interval cap"))
        .transpose()
}

/// `read`'s answer, read again `retry` after each failure, for at most `within`.
/// Error cases:
/// - no read succeeds within `within`
pub(crate) async fn retrying<F, Fut>(mut read: F, retry: Duration, within: Duration) -> anyhow::Result<Option<u64>>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = anyhow::Result<Option<u64>>>,
{
    let reads = async {
        loop {
            match read().await {
                Ok(cap) => return cap,
                Err(e) => debug!("the checkpoint store's interval cap is unread; reading it again: {e:#}"),
            }
            tokio::time::sleep(retry).await;
        }
    };
    tokio::time::timeout(within, reads).await.context("no read of the checkpoint store's interval cap succeeded")
}
