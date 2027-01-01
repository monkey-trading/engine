//! This module reads the vouch chains that the schedule's standby check keeps in its lineage (`StandbyLineage`). A
//! key's vouch chain is the list of standby keys that vouched for its registration one after another, up to a key that
//! the vault's signer vouched for. The schedule promotes no key whose chain holds the signing key of a struck epoch, and
//! refuses a registration whose key's chain would hold more than the lineage's `MAX_DEPTH` keys. A check deployed
//! before lineages has no `lineage`, which reverts the read, and these reads then report no chain and no cap.

use alloy::primitives::Address;
use alloy::sol;
use alloy::sol_types::SolCall;
use anyhow::Context;

use super::{AgreedBlock, call};

// As the standby check and its lineage declare them.
sol! {
    function lineage() external view returns (address);
    function MAX_DEPTH() external view returns (uint8);
    function chainOf(address key) external view returns (address[] memory chain);
}

/// The lineage of `check`, the schedule's standby check, at `block`. `None` when the check has no `lineage`, so the
/// read reverts.
/// Error cases:
/// - the read fails for another reason, or its return does not decode
pub(crate) async fn lineage_of(block: &impl AgreedBlock, check: Address) -> anyhow::Result<Option<Address>> {
    let Some(out) = block.call_or_revert("standby_lineage", check, lineageCall {}.abi_encode().into()).await? else {
        return Ok(None);
    };
    Ok(Some(lineageCall::abi_decode_returns(&out).context("decoding standby_lineage")?))
}

/// The vouch chain of standby key `key` that `lineage` keeps at `block`, the key's voucher first. It is empty for a key
/// that the vault's signer vouched for.
/// Error cases:
/// - the read fails, or its return does not decode
pub(crate) async fn chain_of(block: &impl AgreedBlock, lineage: Address, key: Address) -> anyhow::Result<Vec<Address>> {
    call(block, "standby_chain", lineage, chainOfCall { key }).await
}

/// Whether standby key `voucher` may vouch for a registration at `block`: its vouch chain holds fewer keys than the
/// lineage's `MAX_DEPTH`, so the registered key's chain stays within it. Always true when `check` has no lineage.
/// Error cases:
/// - a read fails
pub(super) async fn below_cap(block: &impl AgreedBlock, check: Address, voucher: Address) -> anyhow::Result<bool> {
    let Some(lineage) = lineage_of(block, check).await? else { return Ok(true) };
    let most = call(block, "standby_max_depth", lineage, MAX_DEPTHCall {}).await?;
    Ok(chain_of(block, lineage, voucher).await?.len() < usize::from(most))
}
