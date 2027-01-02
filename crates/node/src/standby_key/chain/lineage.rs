//! This module reads the vouch chains that the schedule's standby check stores in its lineage (`StandbyLineage`). A
//! key's vouch chain lists the standby keys that vouched for its registration, one after another. It ends at the first
//! key whose voucher was the vault's signer. The schedule promotes no key whose chain holds the signing key of a
//! struck epoch. It rejects a registration whose key's chain would hold more than the lineage's `MAX_DEPTH` keys.
//!
//! A check deployed before lineages has no `lineage`, so that read reverts. These reads then report no lineage, and
//! their callers read no chain and apply no cap. Whether a key is promotable is the check's own answer
//! (`vouches::check_excludes`), which this module does not compute.

use alloy::primitives::Address;
use alloy::sol;
use alloy::sol_types::SolCall;
use anyhow::Context;
use tracing::debug;

use crate::standby_key::chain::{AgreedBlock, call};

// The standby check and its lineage declare these functions.
sol! {
    function lineage() external view returns (address);
    function MAX_DEPTH() external view returns (uint8);
    function chainOf(address key) external view returns (address[] memory chain);
}

/// Returns the lineage of `check`, the schedule's standby check, at `block`. Returns `None` when the check has no
/// `lineage`, so the read reverts.
/// Error cases:
/// - the read fails for another reason, or its return does not decode
pub(crate) async fn lineage_of(block: &impl AgreedBlock, check: Address) -> anyhow::Result<Option<Address>> {
    let Some(out) = block.call_or_revert("standby_lineage", check, lineageCall {}.abi_encode().into()).await? else {
        return Ok(None);
    };
    Ok(Some(lineageCall::abi_decode_returns(&out).context("decoding standby_lineage")?))
}

/// Returns the vouch chain of standby key `key` that `lineage` stores at `block`, the key's voucher first. The chain is
/// empty for a key that the vault's signer vouched for.
/// Error cases:
/// - the read fails, or its return does not decode
pub(crate) async fn chain_of(block: &impl AgreedBlock, lineage: Address, key: Address) -> anyhow::Result<Vec<Address>> {
    call(block, "standby_chain", lineage, chainOfCall { key }).await
}

/// Returns whether standby key `voucher` may vouch for a registration at `block`. It may while its vouch chain holds
/// fewer keys than the lineage's `MAX_DEPTH`, so that the registered key's chain stays within the cap. It always may
/// when `check` has no lineage. A voucher at the cap is logged at debug with its depth and the cap.
/// Error cases:
/// - a read fails
pub(super) async fn below_cap(block: &impl AgreedBlock, check: Address, voucher: Address) -> anyhow::Result<bool> {
    let Some(lineage) = lineage_of(block, check).await? else { return Ok(true) };
    let most = call(block, "standby_max_depth", lineage, MAX_DEPTHCall {}).await?;
    let depth = chain_of(block, lineage, voucher).await?.len();
    if depth >= usize::from(most) {
        debug!(%voucher, depth, cap = most, "the voucher's chain is at the cap, so it vouches for no registration");
        return Ok(false);
    }
    Ok(true)
}
