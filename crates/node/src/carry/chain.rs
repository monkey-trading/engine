//! What the chain says of a move to this node's vault, read at one finalized block through the custody quorum:
//! the source vault's signer, last accepted checkpoint and registry, the registry's vault, rotation switch,
//! operator in effect and staking contract, the vault MONKEY's minter follows, and the tokens the minter mints and
//! the staking contract holds.

use alloy::primitives::{Address, B256};
use alloy::sol;
use alloy::sol_types::SolCall;
use anyhow::{Context, ensure};

use engine_core::carry::CarrySource;

use crate::custody::{Quorum, VaultReader};

// The getters the start reads, as `contracts/src/Vault.sol`, `OperatorRegistry.sol` and `MonkeyMinter.sol`
// declare them.
sol! {
    function checkpointSigner() external view returns (address);
    function hasCheckpoint() external view returns (bool);
    function latestSeq() external view returns (uint64);
    function latestRoot() external view returns (bytes32);
    function vault() external view returns (address);
    function registry() external view returns (address);
    function monkey() external view returns (address);
    function staking() external view returns (address);
    function rotationSwitch() external view returns (bool);
    function operatorInEffect() external view returns (address candidate, address adminKey, bytes32 adminPqKeyId, bytes32 release, uint64 since);
}

/// The contracts a move's start reads, besides the custody vault the quorum is bound to.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MoveContracts {
    /// The source log's vault.
    pub source: Address,
    pub registry: Address,
    pub minter: Address,
    pub staking: Address,
}

/// What the chain says of the move at one finalized block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MoveState {
    /// The finalized block read.
    pub block: u64,
    /// The source vault's checkpoint signer: zero once the guardian has retired it.
    pub source_signer: Address,
    /// The source vault's last accepted checkpoint and its root, if it holds one.
    pub source_checkpoint: Option<(u64, B256)>,
    /// The registry the source vault reads, whose staking contract the source log mirrored.
    pub source_registry: Address,
    pub registry_vault: Address,
    pub rotation_switch: bool,
    /// The admin key of the registry's operator in effect, and the PQ key id of its ML-DSA-65 key.
    pub admin_key: Address,
    pub admin_pq_key_id: B256,
    /// The staking contract the registry deployed, as it records it.
    pub registry_staking: Address,
    /// The vault MONKEY's minter mints against.
    pub minter_vault: Address,
    /// The token the minter mints, and the one the staking contract holds.
    pub minter_token: Address,
    pub staking_token: Address,
}

/// Returns whether `source`, the source checkpoint that a log's carried genesis names, is still the last checkpoint the
/// source vault accepted. The custody quorum reads the source vault at one finalized block. It reads only from
/// providers that serve the configured chain and a vault holding the configured token. A strike of the source vault
/// can still refuse a checkpoint that its challenge window holds, and the carried source then no longer stands.
///
/// The engine proves each carried part against the root that the carry names, so only the source vault's record
/// authenticates that root. A promoted member checks the source before it goes on from a carried genesis's end
/// (`node::member::promoted`).
/// Error cases:
/// - the configuration names no EVM custody, or the custody quorum cannot be built
/// - the providers lack an identity, finality or call quorum, serve another chain or token, or answer what does not
///   decode
pub(crate) async fn source_accepted(cfg: &crate::config::NodeConfig, source: CarrySource) -> anyhow::Result<bool> {
    let evm = cfg.custody.evm.as_ref().context("a carried genesis needs [custody.evm]")?;
    let quorum = crate::custody::ContractQuorum::connect(&cfg.custody, "carry")?;
    let quorum = quorum.quorum();
    let identity = quorum.identity().await?;
    let (served, held) = (identity.chain_id, identity.token);
    ensure!(
        (served, held) == (cfg.custody.chain_id, Some(evm.usdc)),
        "the providers serve chain {served} and token {held:?}, not the configured chain {} and token {}",
        cfg.custody.chain_id,
        evm.usdc
    );
    let at = quorum.withdrawal_finality().await?.tagged.context("custody providers name no finalized block")?;
    let accepted = latest_checkpoint(quorum, at, Address::from(source.vault.0)).await?;
    Ok(source.chain_id == cfg.custody.chain_id && accepted == Some((source.seq, source.root)))
}

/// Returns the last checkpoint the vault `source` accepted, and its root, as the quorum reads it at the block `at`.
/// Returns `None` while the vault holds no checkpoint.
/// Error cases:
/// - the providers lack a call quorum, or answer what does not decode as the getters' returns
async fn latest_checkpoint<R: VaultReader + Sync>(
    quorum: &Quorum<R>,
    at: crate::custody::BlockRef,
    source: Address,
) -> anyhow::Result<Option<(u64, B256)>> {
    let call = |operation, data: Vec<u8>| quorum.call_as(operation, at, source, data.into());
    let held = hasCheckpointCall::abi_decode_returns(
        &call("carry_source_checkpoint", hasCheckpointCall {}.abi_encode()).await?,
    )
    .context("the source vault's hasCheckpoint")?;
    if !held {
        return Ok(None);
    }
    let seq = latestSeqCall::abi_decode_returns(&call("carry_source_seq", latestSeqCall {}.abi_encode()).await?)
        .context("the source vault's latestSeq")?;
    // The latest root, which a vault reads from its checkpoint store and an earlier vault held itself.
    let root = latestRootCall::abi_decode_returns(&call("carry_source_root", latestRootCall {}.abi_encode()).await?)
        .context("the source vault's latestRoot")?;
    Ok(Some((seq, root)))
}

/// The move's state at the quorum's finalized block, from providers that serve `chain_id` and a vault holding
/// `token`.
/// Error cases:
/// - the providers lack an identity, finality or call quorum, or name no finalized block
/// - they serve another chain or token than the configured deployment's
/// - a contract answers what does not decode as its getter's return
pub(crate) async fn read<R: VaultReader + Sync>(
    quorum: &Quorum<R>,
    contracts: MoveContracts,
    (chain_id, token): (u64, Address),
) -> anyhow::Result<MoveState> {
    let identity = quorum.identity().await?;
    let (served, held) = (identity.chain_id, identity.token);
    ensure!(
        (served, held) == (chain_id, Some(token)),
        "the providers serve chain {served} and token {held:?}, not the configured chain {chain_id} and token {token}"
    );
    let at = quorum.withdrawal_finality().await?.tagged.context("custody providers name no finalized block")?;
    let call = |operation, to, data: Vec<u8>| quorum.call_as(operation, at, to, data.into());
    let MoveContracts { source, registry, minter, staking } = contracts;
    let source_signer = checkpointSignerCall::abi_decode_returns(
        &call("carry_source_signer", source, checkpointSignerCall {}.abi_encode()).await?,
    )
    .context("the source vault's checkpointSigner")?;
    let source_checkpoint = latest_checkpoint(quorum, at, source).await?;
    let source_registry =
        registryCall::abi_decode_returns(&call("carry_source_registry", source, registryCall {}.abi_encode()).await?)
            .context("the source vault's registry")?;
    let registry_vault =
        vaultCall::abi_decode_returns(&call("carry_registry_vault", registry, vaultCall {}.abi_encode()).await?)
            .context("the registry's vault")?;
    let rotation_switch = rotationSwitchCall::abi_decode_returns(
        &call("carry_registry_rotation", registry, rotationSwitchCall {}.abi_encode()).await?,
    )
    .context("the registry's rotationSwitch")?;
    let operator = operatorInEffectCall::abi_decode_returns(
        &call("carry_registry_operator", registry, operatorInEffectCall {}.abi_encode()).await?,
    )
    .context("the registry's operatorInEffect")?;
    let registry_staking =
        stakingCall::abi_decode_returns(&call("carry_registry_staking", registry, stakingCall {}.abi_encode()).await?)
            .context("the registry's staking contract")?;
    let minter_vault =
        vaultCall::abi_decode_returns(&call("carry_minter_vault", minter, vaultCall {}.abi_encode()).await?)
            .context("the minter's vault")?;
    let minter_token =
        monkeyCall::abi_decode_returns(&call("carry_minter_token", minter, monkeyCall {}.abi_encode()).await?)
            .context("the minter's token")?;
    let staking_token =
        monkeyCall::abi_decode_returns(&call("carry_staking_token", staking, monkeyCall {}.abi_encode()).await?)
            .context("the staking contract's token")?;
    Ok(MoveState {
        block: at.number,
        source_signer,
        source_checkpoint,
        source_registry,
        registry_vault,
        rotation_switch,
        admin_key: operator.adminKey,
        admin_pq_key_id: operator.adminPqKeyId,
        registry_staking,
        minter_vault,
        minter_token,
        staking_token,
    })
}
