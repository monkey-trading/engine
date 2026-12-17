//! The vault's checkpoint log read: every `CheckpointPosted` event its checkpoint store emitted over a block range.

use alloy::rpc::types::{Filter, Log};
use alloy::sol;
use alloy::sol_types::SolEvent;
use anyhow::{Context, ensure};

use crate::custody::evm::PostedCheckpoint;
use crate::custody::rpc::VaultRpc;

// As `contracts/src/CheckpointStore.sol` declares it.
sol! {
    event CheckpointPosted(uint64 indexed seq, bytes32 root, bytes signature);
}

impl VaultRpc {
    /// Every `CheckpointPosted` event of the vault's checkpoint store over blocks `from..=to`, in one log read, in chain
    /// order.
    /// Error cases:
    /// - the range is empty, or the request fails or times out
    /// - a log is removed, lacks its position, does not decode, or lies outside the range
    pub(super) async fn ranged_checkpoints(&self, from: u64, to: u64) -> anyhow::Result<Vec<PostedCheckpoint>> {
        ensure!(from <= to, "checkpoint range is empty");
        let filter = Filter::new()
            .address(crate::checkpoints::store::address(engine_core::types::AccountId(self.vault.0.0)))
            .event_signature(CheckpointPosted::SIGNATURE_HASH)
            .from_block(from)
            .to_block(to);
        let logs = self.deadline("eth_getLogs", self.client.request::<_, Vec<Log>>("eth_getLogs", (filter,))).await?;
        let mut posted = logs.iter().map(decode).collect::<anyhow::Result<Vec<_>>>()?;
        ensure!(posted.iter().all(|event| (from..=to).contains(&event.block)), "a checkpoint log is outside the range");
        posted.sort_by_key(|event| (event.block, event.log_index));
        Ok(posted)
    }
}

/// One log as a posted checkpoint.
/// Error cases:
/// - the log is removed, lacks its position, or does not decode as `CheckpointPosted`
fn decode(log: &Log) -> anyhow::Result<PostedCheckpoint> {
    ensure!(!log.removed, "a removed checkpoint log");
    let block = log.block_number.context("a checkpoint log without a block number")?;
    let block_hash = log.block_hash.context("a checkpoint log without a block hash")?;
    let log_index = log.log_index.context("a checkpoint log without a log index")?;
    let event = CheckpointPosted::decode_log(&log.inner).context("decoding CheckpointPosted")?.data;
    Ok(PostedCheckpoint { seq: event.seq, root: event.root, block, block_hash, log_index })
}
