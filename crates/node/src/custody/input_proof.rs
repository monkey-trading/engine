//! The `InputProof` the config names (`[checkpoints] input_proof`), read at each start through the custody quorum at the
//! block the withdrawal-finality tag names: it must have code there, serve this vault and be one of the vault's dispute
//! contracts, the only ones whose proofs strike, and its allowed lag is what the checkpoint gate holds checkpoints
//! within (`sequencer::checkpoints::inputs`). A start whose config names none while the vault keeps a deposit counter
//! with code there raises Warning `input_proof_unconfigured`: that vault's input proof could strike a checkpoint the
//! gate held for no lag.

use std::time::Duration;

use alloy::primitives::Address;
use alloy::sol_types::SolCall;
use anyhow::{Context, ensure};
use tracing::{info, warn};

use crate::config::CustodySection;
use crate::custody::evm::VaultReader;
use crate::custody::{ContractQuorum, Quorum, read_released_on};

alloy::sol! {
    function vault() external view returns (address);
    function allowedLag() external view returns (uint64);
    function isDisputeContract(address account) external view returns (bool);
    function depositInputs() external view returns (address);
}

/// The allowed lag of the `InputProof` contract `input_proof`, read as `read_input_lag` reads it.
/// Error cases:
/// - the quorum cannot be built, or `custody.vault` does not parse
/// - see `read_input_lag`
pub(crate) async fn input_lag(cfg: &CustodySection, input_proof: Address) -> anyhow::Result<Duration> {
    let quorum = ContractQuorum::connect(cfg, "input_proof")?;
    let vault: Address = cfg.vault.parse().context("custody.vault")?;
    read_input_lag(quorum.quorum(), vault, input_proof).await
}

/// The allowed lag, in seconds, of the `InputProof` contract `input_proof`, which must serve `vault` and be one of its
/// dispute contracts, each read through `quorum` at the block the withdrawal-finality tag names.
/// Error cases:
/// - the quorum lacks an answer, or an answer does not decode
/// - the contract has no code there, serves another vault, or the vault does not name it among its dispute contracts
pub(super) async fn read_input_lag<R: VaultReader + Sync>(
    quorum: &Quorum<R>,
    vault: Address,
    input_proof: Address,
) -> anyhow::Result<Duration> {
    let calls = |_| {
        vec![
            ("input_proof_vault", input_proof, vaultCall {}.abi_encode().into()),
            ("input_proof_lag", input_proof, allowedLagCall {}.abi_encode().into()),
            ("input_proof_named", vault, isDisputeContractCall { account: input_proof }.abi_encode().into()),
        ]
    };
    let (block, _, answers) = read_released_on(quorum, calls).await?;
    ensure!(
        !answers[0].is_empty(),
        "InputProof {input_proof} has no code at the withdrawal-finality tag's block {}",
        block.number
    );
    let served = vaultCall::abi_decode_returns(&answers[0]).context("decoding InputProof's vault")?;
    ensure!(served == vault, "InputProof {input_proof} serves vault {served}, not custody.vault {vault}");
    let named =
        isDisputeContractCall::abi_decode_returns(&answers[2]).context("decoding the vault's dispute contracts")?;
    ensure!(
        named,
        "custody.vault {vault} does not name InputProof {input_proof} among its dispute contracts at block {}, so its \
         proofs strike nothing",
        block.number
    );
    let lag = allowedLagCall::abi_decode_returns(&answers[1]).context("decoding InputProof's allowed lag")?;
    info!(%input_proof, lag, "InputProof's allowed lag read");
    Ok(Duration::from_secs(lag))
}

/// Raises Warning `input_proof_unconfigured` where the vault keeps a deposit counter with code, as
/// `read_deposit_counter` reads it, for a start whose config names no `InputProof`. A failed read is logged, and the
/// start goes on.
pub(crate) async fn warn_unconfigured(cfg: &CustodySection) {
    let read = async {
        let quorum = ContractQuorum::connect(cfg, "deposit_inputs")?;
        let vault: Address = cfg.vault.parse().context("custody.vault")?;
        read_deposit_counter(quorum.quorum(), vault).await
    };
    match read.await {
        Ok(Some(counter)) => warn!(
            alert = "input_proof_unconfigured",
            %counter,
            "the vault counts its deposits in {counter} and [checkpoints] names no input_proof, so no checkpoint is held \
             for an input proof's allowed lag"
        ),
        Ok(None) => {}
        Err(e) => warn!("could not read whether the vault counts its deposits: {e:#}"),
    }
}

/// The deposit counter the vault's `depositInputs()` names at the block the withdrawal-finality tag names, read
/// through `quorum`, where the counter has code there: `None` for a vault that keeps none, whose call reverts or names
/// no address.
/// Error cases:
/// - the quorum lacks an answer, or the answer does not decode
pub(super) async fn read_deposit_counter<R: VaultReader + Sync>(
    quorum: &Quorum<R>,
    vault: Address,
) -> anyhow::Result<Option<Address>> {
    quorum.identity().await?;
    let block = quorum.withdrawal_finality().await?.tagged.context("custody providers name no final block")?;
    let call = depositInputsCall {}.abi_encode().into();
    let Some(answer) = quorum.call_or_revert_as("deposit_inputs", block, vault, call).await? else { return Ok(None) };
    if answer.is_empty() {
        return Ok(None);
    }
    let counter = depositInputsCall::abi_decode_returns(&answer).context("decoding the vault's deposit counter")?;
    if counter.is_zero() {
        return Ok(None);
    }
    let code = quorum.code_as("deposit_inputs_code", block, counter).await?;
    Ok((!code.is_empty()).then_some(counter))
}
