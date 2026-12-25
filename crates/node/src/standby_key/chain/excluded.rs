//! Whether a strike made a member's standby key unpromotable.

use alloy::primitives::Address;
use engine_core::types::AccountId;

use super::{StandbyChain, StandbyDomain, call, standbyExcludedCall, standbyOfCall};

/// Whether the schedule holds `key` as `candidate`'s standby key but never promotes it, because a struck signer epoch
/// vouched for it, directly or through keys it vouched for, or the key was once the vault's signer
/// (`CheckpointStore.standbyExcluded`), at the latest agreed block. The schedule never registers the key again.
/// Error cases:
/// - a read fails
pub(crate) async fn excluded(
    chain: &impl StandbyChain,
    domain: &StandbyDomain,
    candidate: AccountId,
    key: AccountId,
) -> anyhow::Result<bool> {
    let block = chain.latest().await?;
    let record =
        call(&block, "standby_record", domain.schedule, standbyOfCall { candidate: Address::from(candidate.0) });
    let record = record.await?;
    if record.key != Address::from(key.0) {
        return Ok(false);
    }
    let store = crate::checkpoints::store::address(AccountId(domain.vault.0.0));
    let excluded = standbyExcludedCall { key: record.key, vouchedUnder: record.vouchedUnder };
    call(&block, "standby_excluded", store, excluded).await
}
