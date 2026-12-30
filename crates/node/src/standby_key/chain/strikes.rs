//! What a strike leaves for a member to read: whether it retired the signer a promotion's checkpoint came from, and
//! whether it made the member's standby key unpromotable.

use alloy::primitives::Address;
use alloy::sol;
use alloy::sol_types::SolCall;
use engine_core::types::AccountId;

use super::{AgreedBlock, StandbyChain, StandbyDomain, call, checkpointEpochAtCall, struckEpochCall};

// As the schedule declares it from strikes on: a schedule from before returns four words.
sol! {
    function standbyOf(address candidate)
        external view returns (address key, bytes32 pqKeyId, bytes32 release, uint64 at, uint64 vouchedUnder);
}

/// Whether the schedule holds `key` as `candidate`'s standby key but never promotes it, at the latest agreed block:
/// the key was once the vault's signer, or a strike marked the epoch of every vouch it keeps and it has no root vouch
/// (`StandbyCheck.excluded`). The schedule never registers the key again, and its check takes no further vouch for it.
/// False on contracts deployed before kept vouches, whose check answers no `excluded`.
/// Error cases:
/// - a read fails for another reason than such contracts
pub(crate) async fn excluded(
    chain: &impl StandbyChain,
    domain: &StandbyDomain,
    candidate: AccountId,
    key: AccountId,
) -> anyhow::Result<bool> {
    let block = chain.latest().await?;
    let call = standbyOfCall { candidate: Address::from(candidate.0) };
    let out = block.call("standby_record", domain.schedule, call.abi_encode().into()).await?;
    let Ok(record) = standbyOfCall::abi_decode_returns(&out) else { return Ok(false) };
    if record.key != Address::from(key.0) {
        return Ok(false);
    }
    let check = super::vouches::check_address(&block, domain).await?;
    match super::vouches::check_excludes(&block, check, record.key).await {
        Ok(excluded) => Ok(excluded),
        Err(e) if format!("{e:#}").contains("revert") => Ok(false),
        Err(e) => Err(e),
    }
}

/// Whether a strike retired the signer of the epoch that signed checkpoint `seq`, or of a later epoch, at `block`
/// (`Vault.struckEpoch`); false on a vault deployed before strikes, which reverts that read.
/// Error cases:
/// - a read fails for another reason than such a revert
pub(super) async fn retired_through(
    block: &impl AgreedBlock,
    domain: &StandbyDomain,
    seq: u64,
) -> anyhow::Result<bool> {
    let retired = match call(block, "standby_struck_epoch", domain.vault, struckEpochCall {}).await {
        Ok(retired) => retired,
        Err(e) if format!("{e:#}").contains("revert") => return Ok(false),
        Err(e) => return Err(e),
    };
    if retired == 0 {
        return Ok(false);
    }
    let store = crate::checkpoints::store::address(AccountId(domain.vault.0.0));
    let signed = match seq {
        0 => 0,
        seq => call(block, "standby_checkpoint_epoch", store, checkpointEpochAtCall { seq }).await?,
    };
    Ok(retired >= signed)
}
