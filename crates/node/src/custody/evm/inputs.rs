//! The input counters at the custody adapter (`engine_core::inputs`). From `V121`, before the log records its
//! counters, the deposit watcher sequences `InitInputCounters` (`init`) at the first point the log's consumed events
//! line up with a block the custody quorum reads the counts at; until then a fresh log's staking mirror waits, and any
//! other goes on uncounted. With an input proof configured it also reads the contracts that proof resolves each source
//! to, for the input hold (`sources`). Each
//! source the config names whose contract answers `inputCount()` is counted; a contract with no code counts from zero,
//! as it has emitted nothing, and one whose `inputCount()` reverts counts nothing and is left out. The vault is
//! counted while its `depositInputs()`, read at the finalised tag where the vault has code, names a counter.

use alloy::primitives::{Address, B256, U256};
use alloy::sol;
use alloy::sol_types::SolCall;
use anyhow::{Context, anyhow};
use engine_core::inputs::{InputCounter, InputSource};
use engine_core::protocol::ProtocolVersion;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tracing::{debug, info};

use crate::custody::credit::query;
use crate::custody::evm::{BlockRef, DepositWatcher, VaultReader};
use crate::custody::stall::PollError;
use crate::sequencer::{InputHold, Request};

mod init;
mod sources;

/// The watcher's input counter state.
#[derive(Default)]
pub(in crate::custody) struct InputWatch {
    /// The vault's deposit counter, once read: `None` inside for a vault that keeps none.
    deposits: Option<Option<Address>>,
    /// The alerts the init has raised since it last recorded the counters, each once (`init`).
    init_alerts: Vec<&'static str>,
    /// A poll since the start has found the counters recorded, and ended the init's episodes.
    init_settled: bool,
    /// Where the scan's time and the input proof's sources are published to the sequencer, and the allowed lag,
    /// with which the sources are read (`sources`).
    pub(in crate::custody) hold: InputHold,
    /// When the input proof's sources were last read; unset, the next poll reads them.
    pub(in crate::custody) sources_read: Option<Instant>,
    /// Each source paged as one the log will not count, with its alert.
    paged: Vec<(InputSource, &'static str)>,
    /// A read of the sources has failed since the last that succeeded, and paged it.
    unread: bool,
    /// A read since the start has ended the episodes an earlier process may have left open.
    settled: bool,
}

sol! {
    function inputCount() external view returns (uint256);
    function inputHashAt(uint256 n) external view returns (bytes32);
    function depositInputs() external view returns (address);
}

/// The count `contract` answers `inputCount()` with in block `at`: zero where it has no code, as before its
/// deployment, and `None` where the call reverts, as at a contract that counts nothing.
/// Error cases:
/// - stalled: the read fails or lacks a quorum, or its answer does not decode or passes `u64`
pub(in crate::custody) async fn read_count<V: VaultReader>(
    reader: &V,
    at: BlockRef,
    contract: Address,
) -> Result<Option<u64>, PollError> {
    let call = inputCountCall {}.abi_encode().into();
    let Some(out) = reader.contract_call_or_revert(at, contract, call).await.map_err(PollError::rpc)? else {
        return Ok(None);
    };
    if out.is_empty() {
        return Ok(Some(0));
    }
    let count = inputCountCall::abi_decode_returns(&out).context("decoding inputCount").map_err(PollError::rpc)?;
    let count = u64::try_from(count)
        .map_err(|_| PollError::inconsistent(anyhow!("{contract} counts {count} inputs, past u64")))?;
    Ok(Some(count))
}

/// `contract`'s counter in block `at`: its count and its running hash after them, `None` as `read_count` reads it.
/// Error cases:
/// - stalled: a read fails or lacks a quorum, or an answer does not decode
pub(in crate::custody) async fn read_counter<V: VaultReader>(
    reader: &V,
    at: BlockRef,
    contract: Address,
) -> Result<Option<InputCounter>, PollError> {
    let Some(count) = read_count(reader, at, contract).await? else { return Ok(None) };
    if count == 0 {
        return Ok(Some(InputCounter::default()));
    }
    Ok(Some(InputCounter { count, hash: read_hash(reader, at, contract, count).await? }))
}

/// `contract`'s running hash after its `count`-th input, in block `at`.
/// Error cases:
/// - stalled: the read fails, reverts or lacks a quorum, or its answer does not decode
async fn read_hash<V: VaultReader>(reader: &V, at: BlockRef, contract: Address, count: u64) -> Result<B256, PollError> {
    let call = inputHashAtCall { n: U256::from(count) }.abi_encode().into();
    let out = reader.contract_call(at, contract, call).await.map_err(PollError::rpc)?;
    inputHashAtCall::abi_decode_returns(&out).context("decoding inputHashAt").map_err(PollError::rpc)
}

impl<V: VaultReader> DepositWatcher<V> {
    /// The mirrored contracts the config names, each with its source, in the digest's order; none without staking.
    pub(super) fn chain_sources(&self) -> Vec<(InputSource, Address)> {
        let Some((cursor, ..)) = &self.staking else { return Vec::new() };
        let named = [
            (InputSource::Staking, Some(cursor.contract)),
            (InputSource::Registry, self.registry.map(|(contract, _)| contract)),
            (InputSource::Schedule, self.schedule.map(|(contract, _)| contract)),
            (InputSource::Vote, self.vote.map(|(contract, _)| contract)),
            (InputSource::FaultProof, self.fault_proof.map(|(contract, _)| contract)),
        ];
        named.into_iter().filter_map(|(source, contract)| Some((source, contract?))).collect()
    }

    /// The vault's deposit counter as its `depositInputs()` names it in `tag`, the block the finalised tag names:
    /// `None` while there is no tag or the vault has no code there, and inside `None` for a vault that keeps none,
    /// whose call reverts or names no address. An answer from the vault's code is kept, as the counter is immutable.
    /// Error cases:
    /// - stalled: the read fails or lacks a quorum, or its answer does not decode
    pub(super) async fn deposit_inputs(&mut self, tag: Option<BlockRef>) -> Result<Option<Option<Address>>, PollError> {
        if self.inputs.deposits.is_some() {
            return Ok(self.inputs.deposits);
        }
        let Some(at) = tag else { return Ok(None) };
        let call = depositInputsCall {}.abi_encode().into();
        let counter = match self.vault.contract_call_or_revert(at, self.cursor.vault, call).await {
            Ok(Some(out)) if out.is_empty() => {
                debug!(block = at.number, "the vault has no code at the finalised tag");
                return Ok(None);
            }
            Ok(Some(out)) => {
                let address = depositInputsCall::abi_decode_returns(&out).context("decoding depositInputs");
                Some(address.map_err(PollError::rpc)?).filter(|address| !address.is_zero())
            }
            Ok(None) => None,
            Err(cause) => return Err(PollError::rpc(cause)),
        };
        info!(counter = ?counter, block = at.number, "the vault's deposit counter read");
        self.inputs.deposits = Some(counter);
        Ok(self.inputs.deposits)
    }

    /// Whether the receipts the scan reads carry their vault event (`DepositReceipt::event`): from `V121`, for a
    /// vault that keeps a deposit counter, as `deposit_inputs` reads it at `tag`, the finalised tag.
    /// Error cases:
    /// - stalled: the counter's read fails
    /// - fatal: the sequencer has stopped
    pub(super) async fn receipt_events(
        &mut self,
        tx: &mpsc::Sender<Request>,
        tag: Option<BlockRef>,
    ) -> Result<bool, PollError> {
        let version = query(tx, |engine| engine.protocol_version()).await.map_err(PollError::Fatal)?;
        if version < ProtocolVersion::V121 {
            return Ok(false);
        }
        Ok(self.deposit_inputs(tag).await?.flatten().is_some())
    }
}
