//! What a strike leaves for a member to read: whether it retired the signer a promotion's checkpoint came from, and
//! whether it made the member's standby key unpromotable.

use alloy::primitives::Address;
use alloy::sol;
use alloy::sol_types::SolCall;
use anyhow::Context;
use engine_core::types::AccountId;

use super::{AgreedBlock, StandbyChain, StandbyDomain, call, checkpointEpochAtCall, struckEpochCall};

// As the schedule and the store declare them from strikes on. A schedule from before returns four words, and a store
// from before has no `standbyExcluded`.
sol! {
    function standbyOf(address candidate)
        external view returns (address key, bytes32 pqKeyId, bytes32 release, uint64 at, uint64 vouchedUnder);
    function standbyExcluded(address key, uint64 vouchedUnder) external view returns (bool);
}

/// Returns whether the schedule holds `key` as `candidate`'s standby key but never promotes it, at the latest agreed
/// block. The schedule's check answers it (`StandbyCheck.excluded`). A check with no `excluded` leaves the answer to
/// the store, by the epoch of the key's registration (`CheckpointStore.standbyExcluded`). A store with no
/// `standbyExcluded` answers neither, and the key reads as promotable. The schedule never registers the key again, and
/// the check takes no further vouch for it.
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
    if let Some(excluded) = super::vouches::check_excludes(&block, check, record.key).await? {
        return Ok(excluded);
    }
    let store = crate::checkpoints::store::address(AccountId(domain.vault.0.0));
    let call = standbyExcludedCall { key: record.key, vouchedUnder: record.vouchedUnder };
    match block.call_or_revert("standby_excluded_by_store", store, call.abi_encode().into()).await? {
        Some(out) => Ok(standbyExcludedCall::abi_decode_returns(&out)?),
        None => Ok(false),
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
    let read = block.call_or_revert("standby_struck_epoch", domain.vault, struckEpochCall {}.abi_encode().into());
    let Some(out) = read.await? else { return Ok(false) };
    let retired = struckEpochCall::abi_decode_returns(&out).context("decoding standby_struck_epoch")?;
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
