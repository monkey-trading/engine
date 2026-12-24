//! The checkpoint store's strikes (`CheckpointsStruck`), read through the transaction RPC up to its latest block.

use alloy::primitives::U64;
use alloy::rpc::types::{Filter, Log};
use alloy::sol;
use alloy::sol_types::SolEvent;
use anyhow::{Context, ensure};

use crate::checkpoints::rpc::CheckpointRpc;
use crate::checkpoints::strikes::{LOOKBACK_BLOCKS, SPAN_BLOCKS, Strike, Strikes};

// As `contracts/src/CheckpointStore.sol` declares it.
sol! {
    event CheckpointsStruck(
        uint64 indexed epoch,
        address indexed by,
        address signer,
        uint64 firstSeq,
        uint64 refused,
        bool hasCheckpoint,
        uint64 latestSeq,
        bool paused
    );
}

impl CheckpointRpc {
    /// The strikes the vault's checkpoint store recorded from block `from`, or from `LOOKBACK_BLOCKS` before the
    /// latest when it is none, through at most `SPAN_BLOCKS` blocks and no further than the latest, in chain order,
    /// and the block after the last one read.
    /// Error cases:
    /// - a request fails or times out
    /// - a log is removed, lacks its transaction or position, or does not decode as `CheckpointsStruck`
    pub(super) async fn read_strikes(&self, from: Option<u64>) -> anyhow::Result<Strikes> {
        let latest = self.deadline(self.client.request::<_, U64>("eth_blockNumber", ())).await?.to::<u64>();
        let from = from.unwrap_or_else(|| latest.saturating_sub(LOOKBACK_BLOCKS));
        if from > latest {
            return Ok(Strikes { found: Vec::new(), next: from });
        }
        let to = latest.min(from.saturating_add(SPAN_BLOCKS - 1));
        let filter = Filter::new()
            .address(crate::checkpoints::store::address(self.domain.vault))
            .event_signature(CheckpointsStruck::SIGNATURE_HASH)
            .from_block(from)
            .to_block(to);
        let logs = self.deadline(self.client.request::<_, Vec<Log>>("eth_getLogs", (filter,))).await?;
        let mut found = logs.iter().map(decode).collect::<anyhow::Result<Vec<_>>>()?;
        found.sort_by_key(|(position, _)| *position);
        Ok(Strikes { found: found.into_iter().map(|(_, strike)| strike).collect(), next: to + 1 })
    }
}

/// One log as a strike, with its block and index for ordering.
/// Error cases:
/// - the log is removed, lacks its transaction or position, or does not decode as `CheckpointsStruck`
fn decode(log: &Log) -> anyhow::Result<((u64, u64), Strike)> {
    ensure!(!log.removed, "a removed strike log");
    let block = log.block_number.context("a strike log without a block number")?;
    let index = log.log_index.context("a strike log without a log index")?;
    let transaction = log.transaction_hash.context("a strike log without its transaction")?;
    let event = CheckpointsStruck::decode_log(&log.inner).context("decoding CheckpointsStruck")?.data;
    let strike = Strike {
        epoch: event.epoch,
        signer: engine_core::types::AccountId(event.signer.0.0),
        first_seq: event.firstSeq,
        refused: event.refused,
        latest: event.hasCheckpoint.then_some(event.latestSeq),
        paused: event.paused,
        transaction: engine_core::eip712::B256::from(transaction.0),
    };
    Ok(((block, index), strike))
}
