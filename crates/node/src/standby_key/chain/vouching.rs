//! What a vouch for a candidate's standby key depends on: the candidate's registration, its release's approval, the
//! vault's signer, and whether the schedule lists the vouching enclave's own standby key as promotable. The module
//! also reads whether the schedule accepts a registration's vouch from a given voucher (`may_vouch`).

use alloy::primitives::{Address, B256};
use engine_core::types::AccountId;

use crate::standby_key::chain::lineage::below_cap;
use crate::standby_key::chain::vouches::check_address;
use crate::standby_key::chain::{
    AgreedBlock, StandbyChain, StandbyDomain, call, checkpointSignerCall, checkpointSignerPqCall, promotableCall,
    registration_at, standbyHolderCall, standbyOfCall,
};
use crate::tee::SignerPair;

/// What a vouch for a candidate's standby key depends on, at the latest agreed block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VouchView {
    /// The candidate's registered release, `None` while it is not registered.
    pub release: Option<B256>,
    /// Whether the timelock has approved that release for the candidate.
    pub approved: bool,
    /// The vault's current signer.
    pub signer: AccountId,
    /// Whether the schedule lists the vouching enclave's own standby key as promotable.
    pub own_promotable: bool,
}

/// `candidate`'s registration, its release's approval, the vault's signer, and whether the schedule
/// lists `own`, the vouching enclave's standby key, as promotable, all at the latest agreed block.
/// Error cases:
/// - a read fails
pub(crate) async fn vouch_view(
    chain: &impl StandbyChain,
    domain: &StandbyDomain,
    candidate: AccountId,
    own: Option<AccountId>,
) -> anyhow::Result<VouchView> {
    vouch_view_at(&chain.latest().await?, domain, candidate, own).await
}

/// `vouch_view`, at `block`.
/// Error cases:
/// - a read fails
pub(crate) async fn vouch_view_at(
    block: &impl AgreedBlock,
    domain: &StandbyDomain,
    candidate: AccountId,
    own: Option<AccountId>,
) -> anyhow::Result<VouchView> {
    let (release, approved) = registration_at(block, domain, candidate).await?;
    let signer = call(block, "standby_signer", domain.vault, checkpointSignerCall {}).await?;
    let own_promotable = match own {
        Some(own) => {
            let own = Address::from(own.0);
            let holder = call(block, "standby_holder", domain.schedule, standbyHolderCall { key: own }).await?;
            !holder.is_zero()
                && call(block, "standby_promotable", domain.schedule, promotableCall { candidate: holder }).await?
                    == own
        }
        None => false,
    };
    Ok(VouchView { release, approved, signer: AccountId(signer.0.0), own_promotable })
}

/// Returns whether the schedule at `block` accepts a registration's vouch from the pair `voucher`, as
/// `StandbyCheck.check` checks it. The schedule accepts one from the vault's signer pair. It also accepts one from a
/// promotable standby key pair, while that key's vouch chain holds fewer keys than the check's lineage allows
/// (`lineage::below_cap`).
/// Error cases:
/// - a read fails
pub(crate) async fn may_vouch(
    block: &impl AgreedBlock,
    domain: &StandbyDomain,
    voucher: SignerPair,
) -> anyhow::Result<bool> {
    let (voucher, pq_key_id) = (Address::from(voucher.address.0), voucher.pq_key_id);
    if voucher.is_zero() {
        return Ok(false);
    }
    if call(block, "standby_signer", domain.vault, checkpointSignerCall {}).await? == voucher {
        return Ok(call(block, "standby_signer_pq", domain.vault, checkpointSignerPqCall {}).await? == pq_key_id);
    }
    let holder = call(block, "standby_holder", domain.schedule, standbyHolderCall { key: voucher }).await?;
    if holder.is_zero()
        || call(block, "standby_promotable", domain.schedule, promotableCall { candidate: holder }).await? != voucher
        || call(block, "standby_pq", domain.schedule, standbyOfCall { candidate: holder }).await?.pqKeyId != pq_key_id
    {
        return Ok(false);
    }
    let check = check_address(block, domain).await?;
    below_cap(block, check, voucher).await
}
