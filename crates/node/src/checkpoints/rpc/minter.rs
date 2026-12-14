//! The emission schedule a `MonkeyMinter` was deployed with, read through the checkpoint endpoint.

use alloy::eips::{BlockId, BlockNumberOrTag};
use alloy::primitives::{Address, Bytes};
use alloy::rpc::types::TransactionRequest;
use alloy::sol;
use alloy::sol_types::SolCall;
use alloy::transports::RpcError;
use engine_core::emissions::EmissionSchedule;

use crate::checkpoints::minter_schedule::{MinterPredatesCap, budget_from_cap, start_from_seconds};
use crate::checkpoints::rpc::{CheckpointRpc, capCall, monkeyCall};

sol! {
    function emissionsStart() external view returns (uint256);
}

impl CheckpointRpc {
    /// The emission schedule `minter` was deployed with: the period budget its MONKEY cap was derived from, and its
    /// emissions start. All are immutable, so the latest block serves.
    /// Error cases:
    /// - transport, timeout, EVM, or decoding errors, as from an address that is no `MonkeyMinter`
    /// - a cap that no period budget the engine accepts gives (see `budget_from_cap`), or a start past the latest
    ///   stamp
    /// - a minter that reverts `emissionsStart()`, as one deployed before it had one does (`MinterPredatesCap`)
    pub(super) async fn read_minter_schedule(&self, minter: Address) -> anyhow::Result<EmissionSchedule> {
        let at = BlockId::Number(BlockNumberOrTag::Latest);
        let monkey = monkeyCall::abi_decode_returns(&self.call(minter, monkeyCall {}.abi_encode(), at).await?)?;
        let cap = capCall::abi_decode_returns(&self.call(monkey, capCall {}.abi_encode(), at).await?)?;
        let request = TransactionRequest::default().to(minter).input(emissionsStartCall {}.abi_encode().into());
        let start = self
            .deadline(async {
                match self.client.request::<_, Bytes>("eth_call", (request, at)).await {
                    Ok(out) => Ok(Some(out)),
                    // A contract with no such function and no fallback reverts, with no data.
                    Err(RpcError::ErrorResp(payload)) if payload.message.contains("revert") => Ok(None),
                    Err(error) => Err(error),
                }
            })
            .await?
            .ok_or(MinterPredatesCap(minter))?;
        let start = emissionsStartCall::abi_decode_returns(&start)?;
        Ok(EmissionSchedule { start_ms: start_from_seconds(start)?, period_budget: budget_from_cap(cap)? })
    }
}
