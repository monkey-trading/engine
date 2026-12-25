//! The checkpoint store's strikes (`CheckpointsStruck`), read through the transaction RPC up to its latest block, and
//! the vault's record of the signer a strike last retired.

use alloy::eips::BlockId;
use alloy::primitives::{Address, U64};
use alloy::rpc::types::{Filter, Log};
use alloy::sol;
use alloy::sol_types::{SolCall, SolEvent};
use anyhow::{Context, ensure};
use engine_core::types::AccountId;

use crate::checkpoints::rpc::CheckpointRpc;
use crate::checkpoints::strikes::{LOOKBACK_BLOCKS, Retired, Strike, Strikes};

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
        address retired
    );
    function struckEpoch() external view returns (uint64);
    function signerEpoch() external view returns (uint64);
    function signerAtEpoch(uint64 epoch) external view returns (address);
    function checkpointSigner() external view returns (address);
    function epochStruck(uint64 epoch) external view returns (bool);
}

impl CheckpointRpc {
    /// The strikes the vault's checkpoint store recorded from block `from`, or from `LOOKBACK_BLOCKS` before the
    /// latest when it is none, through at most `span` blocks and no further than the latest, in chain order, and the
    /// block after the last one read.
    /// Error cases:
    /// - a request fails or times out
    /// - a log is removed, lacks its transaction or position, or does not decode as `CheckpointsStruck`
    pub(super) async fn read_strikes(&self, from: Option<u64>, span: u64) -> anyhow::Result<Strikes> {
        let latest = self.deadline(self.client.request::<_, U64>("eth_blockNumber", ())).await?.to::<u64>();
        let from = from.unwrap_or_else(|| latest.saturating_sub(LOOKBACK_BLOCKS));
        if from > latest {
            return Ok(Strikes { found: Vec::new(), next: from });
        }
        let to = latest.min(from.saturating_add(span.max(1) - 1));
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

    /// The vault's epoch in force when its checkpoint store records a strike of it, else its `struckEpoch`, with that
    /// epoch's signer and its signer now, all read at one latest block; none while neither names an epoch.
    /// Error cases:
    /// - a request fails or times out, or an answer does not decode
    pub(super) async fn read_retired(&self) -> anyhow::Result<Option<Retired>> {
        let latest = self.deadline(self.client.request::<_, U64>("eth_blockNumber", ())).await?.to::<u64>();
        let (vault, block) = (Address::from(self.domain.vault.0), BlockId::number(latest));
        let store = crate::checkpoints::store::address(self.domain.vault);
        let current =
            signerEpochCall::abi_decode_returns(&self.call(vault, signerEpochCall {}.abi_encode(), block).await?)?;
        let struck = self.call(store, epochStruckCall { epoch: current }.abi_encode(), block).await?;
        let epoch = match epochStruckCall::abi_decode_returns(&struck)? {
            true => current,
            false => {
                struckEpochCall::abi_decode_returns(&self.call(vault, struckEpochCall {}.abi_encode(), block).await?)?
            }
        };
        if epoch == 0 {
            return Ok(None);
        }
        let signer = self.call(vault, signerAtEpochCall { epoch }.abi_encode(), block).await?;
        let current = self.call(vault, checkpointSignerCall {}.abi_encode(), block).await?;
        Ok(Some(Retired {
            epoch,
            signer: AccountId(signerAtEpochCall::abi_decode_returns(&signer)?.0.0),
            current: AccountId(checkpointSignerCall::abi_decode_returns(&current)?.0.0),
        }))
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
        signer: AccountId(event.signer.0.0),
        first_seq: event.firstSeq,
        refused: event.refused,
        latest: event.hasCheckpoint.then_some(event.latestSeq),
        retired: (!event.retired.is_zero()).then_some(AccountId(event.retired.0.0)),
        transaction: engine_core::eip712::B256::from(transaction.0),
        at: (block, index),
    };
    Ok(((block, index), strike))
}

#[cfg(test)]
mod tests;
