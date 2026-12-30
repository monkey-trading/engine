//! The vouches a standby key keeps, as the schedule's `StandbyCheck` records them: a root vouch from the vault's
//! timelock and the signer epochs that vouched for the key. A key with no root vouch rests only on the epochs among
//! them that no strike has marked.

use alloy::primitives::{Address, Bytes};
use alloy::sol;
use alloy::sol_types::SolCall;
use engine_core::types::AccountId;

use super::{AgreedBlock, StandbyDomain, call};
use crate::standby_key::vouch::StandbyRegistration;

// As the schedule and its check declare them from kept vouches on: a schedule from before deployed a check that answers
// none of these.
sol! {
    function standbyCheck() external view returns (address);
    function excluded(address key) external view returns (bool);
    function vouchesOf(address key) external view returns (bool root, uint64[] memory epochs);
    function epochStruck(uint64 epoch) external view returns (bool);
    function addVouch(address candidate, uint64 nonce, uint64 expiry, bytes signature, bytes pqSignature) external;
}

/// The vouches a standby key keeps.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Vouches {
    /// Whether the vault's timelock gave the key a root vouch, which no strike marks.
    pub root: bool,
    /// The signer epochs of its other vouches, struck ones included.
    pub epochs: Vec<u64>,
}

/// The schedule's standby check at `block`.
/// Error cases:
/// - the read fails
pub(crate) async fn check_address(block: &impl AgreedBlock, domain: &StandbyDomain) -> anyhow::Result<Address> {
    call(block, "standby_check", domain.schedule, standbyCheckCall {}).await
}

/// The vouches standby key `key` keeps at `block`, read from `check`.
/// Error cases:
/// - the read fails
pub(crate) async fn vouches(block: &impl AgreedBlock, check: Address, key: AccountId) -> anyhow::Result<Vouches> {
    let kept = call(block, "standby_vouches", check, vouchesOfCall { key: Address::from(key.0) }).await?;
    Ok(Vouches { root: kept.root, epochs: kept.epochs })
}

/// Whether `vouches` rest on something besides signer epoch `epoch` at `block`: a root vouch, or another epoch no
/// strike has marked (`CheckpointStore.epochStruck`).
/// Error cases:
/// - a read fails
pub(crate) async fn rest_beyond(
    block: &impl AgreedBlock,
    domain: &StandbyDomain,
    vouches: &Vouches,
    epoch: u64,
) -> anyhow::Result<bool> {
    if vouches.root {
        return Ok(true);
    }
    let store = crate::checkpoints::store::address(AccountId(domain.vault.0.0));
    for &other in vouches.epochs.iter().filter(|&&other| other != epoch) {
        if !call(block, "standby_epoch_struck", store, epochStruckCall { epoch: other }).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// What a member's key needs to keep a vouch of the signer epoch in force: that epoch, its signer and the schedule's
/// check, which the signer's vouch goes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Due {
    pub epoch: u64,
    pub signer: Address,
    pub check: Address,
}

/// What standby key `key` needs at `block` to keep a vouch of the signer epoch in force (`Due`), `None` while it keeps
/// one.
/// Error cases:
/// - a read fails
pub(crate) async fn revouch_due(
    block: &impl AgreedBlock,
    domain: &StandbyDomain,
    key: AccountId,
) -> anyhow::Result<Option<Due>> {
    let epoch = call(block, "standby_signer_epoch", domain.vault, super::signerEpochCall {}).await?;
    let check = check_address(block, domain).await?;
    if vouches(block, check, key).await?.epochs.contains(&epoch) {
        return Ok(None);
    }
    let signer = call(block, "standby_signer", domain.vault, super::checkpointSignerCall {}).await?;
    Ok(Some(Due { epoch, signer, check }))
}

/// The signer epoch in force at `block`, and how many of `keys` rest on something besides it (`rest_beyond`).
/// Error cases:
/// - a read fails
pub(crate) async fn rest_beyond_epoch(
    block: &impl AgreedBlock,
    domain: &StandbyDomain,
    keys: &[AccountId],
) -> anyhow::Result<(u64, usize)> {
    let epoch = call(block, "standby_signer_epoch", domain.vault, super::signerEpochCall {}).await?;
    let check = check_address(block, domain).await?;
    let mut beyond = 0;
    for &key in keys {
        let kept = vouches(block, check, key).await?;
        beyond += usize::from(rest_beyond(block, domain, &kept, epoch).await?);
    }
    Ok((epoch, beyond))
}

/// Whether `check` never promotes standby key `key` at `block`: it was the vault's signer, or a strike marked the epoch
/// of every vouch it keeps and it has no root vouch (`StandbyCheck.excluded`).
/// Error cases:
/// - the read fails
pub(super) async fn check_excludes(block: &impl AgreedBlock, check: Address, key: Address) -> anyhow::Result<bool> {
    call(block, "standby_excluded", check, excludedCall { key }).await
}

/// `registration`'s vouch as `StandbyCheck.addVouch(candidate, nonce, expiry, signature, pqSignature)`, which anyone may
/// send for `candidate`'s promotable key.
pub(crate) fn add_vouch_calldata(candidate: AccountId, registration: &StandbyRegistration) -> Bytes {
    addVouchCall {
        candidate: Address::from(candidate.0),
        nonce: registration.nonce,
        expiry: registration.expiry,
        signature: Bytes::from(registration.vouch.to_vec()),
        pqSignature: Bytes::from(registration.pq_vouch.clone()),
    }
    .abi_encode()
    .into()
}
