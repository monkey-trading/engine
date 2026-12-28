//! The fake chain's input counters: the contracts that count their inputs, each with the block and running hash of
//! each, and the vault's deposit counter. Any other contract's `inputCount()` reverts, as one that counts nothing does.
//! The addresses the input proof's sources resolve through answer from `addresses`, by contract and selector.

use std::collections::BTreeMap;

use alloy::primitives::{Address, B256, Bytes, U256};
use alloy::sol;
use alloy::sol_types::SolCall;

use crate::custody::evm::BlockRef;
use crate::custody::tests::fakes::ChainState;

sol! {
    function inputCount() external view returns (uint256);
    function inputHashAt(uint256 n) external view returns (bytes32);
    function depositInputs() external view returns (address);
}

/// What the fake chain counts.
#[derive(Default)]
pub(in crate::custody::tests) struct Inputs {
    /// Each counting contract's inputs in order, each the block it was emitted in and the running hash after it.
    pub(in crate::custody::tests) counted: BTreeMap<Address, Vec<(u64, B256)>>,
    /// The deposit counter the vault names; `None` reverts, as a vault that keeps none.
    pub(in crate::custody::tests) deposits: Option<Address>,
    /// The block the vault is deployed in: it answers nothing, having no code, before it.
    pub(in crate::custody::tests) vault_from: u64,
    /// The address each contract answers a call with, by contract and the call's selector.
    pub(in crate::custody::tests) addresses: BTreeMap<(Address, [u8; 4]), Address>,
    /// Every call `addresses` answers fails, as a provider that cannot read it.
    pub(in crate::custody::tests) addresses_fail: bool,
}

impl ChainState {
    /// `data` called on `to` in block `at`, `None` where it reverts: the input counters' reads from `inputs`, and
    /// every other call as `answer_call` answers it.
    /// Error cases:
    /// - as `answer_call`, or a hash read past the count
    pub(super) fn answer_call_or_revert(
        &mut self,
        at: BlockRef,
        to: Address,
        data: &[u8],
    ) -> anyhow::Result<Option<Bytes>> {
        let selector: Option<[u8; 4]> = data.get(..4).and_then(|selector| selector.try_into().ok());
        if let Some(address) = selector.and_then(|selector| self.inputs.addresses.get(&(to, selector))) {
            anyhow::ensure!(!self.inputs.addresses_fail, "connection refused");
            return Ok(Some(Bytes::from(address.into_word().to_vec())));
        }
        if data == (depositInputsCall {}).abi_encode() {
            if at.number < self.inputs.vault_from {
                return Ok(Some(Bytes::new()));
            }
            return Ok(self.inputs.deposits.map(|counter| depositInputsCall::abi_encode_returns(&counter).into()));
        }
        let hash_at = inputHashAtCall::abi_decode(data).ok();
        if data != (inputCountCall {}).abi_encode() && hash_at.is_none() {
            return self.answer_call(at, to, data).map(Some);
        }
        let Some(inputs) = self.inputs.counted.get(&to) else { return Ok(None) };
        let emitted: Vec<B256> =
            inputs.iter().filter(|(block, _)| *block <= at.number).map(|(_, hash)| *hash).collect();
        let Some(call) = hash_at else {
            return Ok(Some(inputCountCall::abi_encode_returns(&U256::from(emitted.len())).into()));
        };
        let n = usize::try_from(call.n)?;
        let hash = match n {
            0 => B256::ZERO,
            _ => *emitted.get(n - 1).ok_or_else(|| anyhow::anyhow!("no input {n} by block {}", at.number))?,
        };
        Ok(Some(inputHashAtCall::abi_encode_returns(&hash).into()))
    }
}
