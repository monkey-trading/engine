//! What the input judgment reads of the chain, each read voted at an agreed block: the configured `InputProof` at a
//! start, which must serve the watched vault and be one of its dispute contracts, and its allowed lag; the contract
//! each source resolves to (`sourceOf`) and its count, a contract that reverts or answers anything but one word
//! counting nothing, as `InputProof` reads it; the hashes and times a judgment needs; and whether anything is left to
//! strike of a checkpoint.

use alloy::primitives::{Address, B256, Bytes, U256};
use alloy::sol_types::SolCall;
use anyhow::Context;

use engine_core::types::AccountId;

use crate::custody::BlockRef;
use crate::watch::chain::WatchChain;
use crate::watch::inputs::abi::{
    allowedLagCall, epochStruckCall, inputCountCall, inputHashAtCall, inputTimeAtCall, isDisputeContractCall,
    sourceOfCall, vaultCall,
};
use crate::watch::inputs::rules::{Counted, SOURCES, Shown, needs};

/// The configured `InputProof` cannot be the watched vault's: a start goes no further.
#[derive(Debug)]
pub(in crate::watch) struct Refused(String);

impl std::fmt::Display for Refused {
    /// Why.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

/// The allowed lag, in seconds, of the `InputProof` at `contract`, read at the agreed block `at`, once it has code
/// there, serves `vault` and the vault names it among its dispute contracts, as the node's start reads it.
/// Error cases:
/// - a read has no quorum, or an answer does not decode
/// - `Refused`: the contract has no code, serves another vault, or the vault does not name it
pub(in crate::watch) async fn check(
    chain: &impl WatchChain,
    at: BlockRef,
    vault: Address,
    contract: Address,
) -> anyhow::Result<u64> {
    let refused = |why: String| anyhow::Error::new(Refused(why));
    let served = chain.view(at, "watch_input_proof_vault", contract, vaultCall {}.abi_encode().into()).await?;
    if served.is_empty() {
        return Err(refused(format!("input_proof {contract} has no code at block {}", at.number)));
    }
    let served = vaultCall::abi_decode_returns(&served).context("decoding InputProof's vault")?;
    if served != vault {
        return Err(refused(format!("input_proof {contract} serves vault {served}, not custody.vault {vault}")));
    }
    let call = isDisputeContractCall { account: contract }.abi_encode().into();
    let named = chain.view(at, "watch_input_proof_named", vault, call).await?;
    if !isDisputeContractCall::abi_decode_returns(&named).context("decoding the vault's dispute contracts")? {
        return Err(refused(format!(
            "custody.vault {vault} does not name input_proof {contract} among its dispute contracts at block {}, so \
             its proofs strike nothing",
            at.number
        )));
    }
    let lag = chain.view(at, "watch_input_proof_lag", contract, allowedLagCall {}.abi_encode().into()).await?;
    allowedLagCall::abi_decode_returns(&lag).context("decoding InputProof's allowed lag")
}

/// Each source as `contract`, the input proof, resolves it at the agreed block `at`, with what `due`, the checkpoints
/// to judge, need read of it; none for a source that resolves to no contract, or to one that counts nothing.
/// Error cases:
/// - a read has no quorum, or an answer does not decode
pub(super) async fn sources(
    chain: &impl WatchChain,
    at: BlockRef,
    contract: Address,
    due: &[&Counted],
) -> anyhow::Result<[Option<Shown>; SOURCES]> {
    let mut shown: [Option<Shown>; SOURCES] = Default::default();
    for (source, slot) in (0u8..).zip(shown.iter_mut()) {
        let call = sourceOfCall { source }.abi_encode().into();
        let out = chain.view(at, "watch_input_source", contract, call).await?;
        let resolved = sourceOfCall::abi_decode_returns(&out).context("decoding a source")?;
        if resolved.is_zero() {
            continue;
        }
        let Some(count) = word(chain, at, resolved, inputCountCall {}.abi_encode().into()).await? else { continue };
        let mut read = Shown { contract: resolved, count: count.saturating_to(), ..Shown::default() };
        for checkpoint in due {
            let (hash, time) = needs(checkpoint.counters[usize::from(source)], read.count);
            if let Some(n) = hash.filter(|n| !read.hashes.contains_key(n)) {
                let out =
                    chain.view(at, "watch_input_hash", resolved, call_at(inputHashAtCall { n: U256::from(n) })).await?;
                read.hashes.insert(n, inputHashAtCall::abi_decode_returns(&out).context("decoding a hash")?);
            }
            if let Some(n) = time.filter(|n| !read.times.contains_key(n)) {
                let out =
                    chain.view(at, "watch_input_time", resolved, call_at(inputTimeAtCall { n: U256::from(n) })).await?;
                read.times.insert(n, inputTimeAtCall::abi_decode_returns(&out).context("decoding a time")?);
            }
        }
        *slot = Some(read);
    }
    Ok(shown)
}

/// Whether nothing is left to strike of `checkpoint` at the agreed block `at`: `vault` no longer holds it at its seq,
/// under its signer epoch and with its digest, or a strike has struck its signer epoch, which leaves a checkpoint past
/// its challenge window held.
/// Error cases:
/// - a read has no quorum, or an answer does not decode
pub(crate) async fn settled(
    chain: &impl WatchChain,
    at: BlockRef,
    vault: Address,
    checkpoint: &Counted,
) -> anyhow::Result<bool> {
    let stored = chain.stored(at, checkpoint.seq).await?;
    let holds = !stored.signer.is_zero()
        && stored.epoch == checkpoint.epoch
        && B256::from(stored.inputs.0) == checkpoint.inputs;
    if !holds {
        return Ok(true);
    }
    let store = crate::checkpoints::store::address(AccountId(vault.0.0));
    let call = epochStruckCall { epoch: checkpoint.epoch }.abi_encode().into();
    let out = chain.view(at, "watch_epoch_struck", store, call).await?;
    epochStruckCall::abi_decode_returns(&out).context("decoding whether an epoch is struck")
}

/// The one word `to` answers `data` with at `at`, as `InputProof` reads a source: none for a revert or any other
/// answer.
/// Error cases:
/// - no quorum
async fn word(chain: &impl WatchChain, at: BlockRef, to: Address, data: Bytes) -> anyhow::Result<Option<U256>> {
    let out = chain.view_or_revert(at, "watch_input_count", to, data).await?;
    Ok(out.filter(|out| out.len() == 32).map(|out| U256::from_be_slice(&out)))
}

/// `call`'s calldata.
fn call_at(call: impl SolCall) -> Bytes {
    call.abi_encode().into()
}
