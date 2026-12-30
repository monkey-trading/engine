//! This module reads the vouches that the schedule's `StandbyCheck` stores for each standby key. A key may hold a root
//! vouch from the vault's timelock, and the signer epochs that vouched for it. A key without a root vouch rests only
//! on those epochs that no strike has marked. A check deployed before kept vouches answers none of these reads, and the
//! reads then report nothing.

use alloy::primitives::{Address, Bytes};
use alloy::sol;
use alloy::sol_types::SolCall;
use engine_core::types::AccountId;
use futures_util::{StreamExt, TryStreamExt, stream};

use super::{AgreedBlock, StandbyDomain, call};
use crate::standby_key::vouch::StandbyRegistration;

/// How many keys' vouches a read of the set takes at a time.
const KEY_READS: usize = 8;

// As the schedule and its check declare them from kept vouches on. A schedule from before deployed a check that answers
// none of these.
sol! {
    function standbyCheck() external view returns (address);
    function excluded(address key) external view returns (bool);
    function vouchesOf(address key) external view returns (bool root, uint64[] memory epochs);
    function epochStruck(uint64 epoch) external view returns (bool);
    function addVouch(address candidate, uint64 nonce, uint64 expiry, bytes signature, bytes pqSignature) external;
}

/// The vouches that a standby key holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Vouches {
    /// Whether the vault's timelock gave the key a root vouch, which no strike marks.
    pub root: bool,
    /// The signer epochs of its other vouches, struck ones included.
    pub epochs: Vec<u64>,
}

/// What a member's key needs so that it holds a vouch of the current signer epoch. The signer's vouch goes to the
/// schedule's check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Due {
    pub epoch: u64,
    pub signer: Address,
    pub check: Address,
}

/// The schedule's standby check at `block`.
/// Error cases:
/// - the read fails
pub(crate) async fn check_address(block: &impl AgreedBlock, domain: &StandbyDomain) -> anyhow::Result<Address> {
    call(block, "standby_check", domain.schedule, standbyCheckCall {}).await
}

/// The vouches that standby key `key` holds at `block`, read from `check`. `None` when the check was deployed before
/// kept vouches, so it reverts the read.
/// Error cases:
/// - the read fails for another reason
pub(crate) async fn vouches(
    block: &impl AgreedBlock,
    check: Address,
    key: AccountId,
) -> anyhow::Result<Option<Vouches>> {
    match call(block, "standby_vouches", check, vouchesOfCall { key: Address::from(key.0) }).await {
        Ok(held) => Ok(Some(Vouches { root: held.root, epochs: held.epochs })),
        Err(e) if reverted(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Whether `vouches` rest on something besides signer epoch `epoch` at `block`. A root vouch counts, and so does
/// another epoch that no strike has marked (`CheckpointStore.epochStruck`).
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

/// What standby key `key` needs at `block` so that it holds a vouch of the current signer epoch (`Due`). `None` while
/// it holds one, while the vault has no signer to vouch, and on a check deployed before kept vouches.
/// Error cases:
/// - a read fails
pub(crate) async fn revouch_due(
    block: &impl AgreedBlock,
    domain: &StandbyDomain,
    key: AccountId,
) -> anyhow::Result<Option<Due>> {
    let epoch = call(block, "standby_signer_epoch", domain.vault, super::signerEpochCall {}).await?;
    let check = check_address(block, domain).await?;
    match vouches(block, check, key).await? {
        Some(held) if !held.epochs.contains(&epoch) => {}
        _ => return Ok(None),
    }
    let signer = call(block, "standby_signer", domain.vault, super::checkpointSignerCall {}).await?;
    Ok((!signer.is_zero()).then_some(Due { epoch, signer, check }))
}

/// The current signer epoch at `block`, and how many of `keys` rest on something besides it (`rest_beyond`). The keys
/// are read `KEY_READS` at a time. `None` on a check deployed before kept vouches.
/// Error cases:
/// - a read fails
pub(crate) async fn rest_beyond_epoch(
    block: &impl AgreedBlock,
    domain: &StandbyDomain,
    keys: &[AccountId],
) -> anyhow::Result<Option<(u64, usize)>> {
    let epoch = call(block, "standby_signer_epoch", domain.vault, super::signerEpochCall {}).await?;
    let check = check_address(block, domain).await?;
    let rests = |key: AccountId| async move {
        match vouches(block, check, key).await? {
            Some(held) => Ok(Some(rest_beyond(block, domain, &held, epoch).await?)),
            None => anyhow::Ok(None),
        }
    };
    let read: Vec<Option<bool>> =
        stream::iter(keys.iter().copied()).map(rests).buffered(KEY_READS).try_collect().await?;
    if read.iter().any(Option::is_none) {
        return Ok(None);
    }
    Ok(Some((epoch, read.into_iter().filter(|rests| *rests == Some(true)).count())))
}

/// Whether `check` never promotes standby key `key` at `block` (`StandbyCheck.excluded`). That holds when the key was
/// the vault's signer, or when it has no root vouch and a strike marked the epoch of every vouch it holds.
/// Error cases:
/// - the read fails, a revert on a check deployed before kept vouches included
pub(super) async fn check_excludes(block: &impl AgreedBlock, check: Address, key: Address) -> anyhow::Result<bool> {
    call(block, "standby_excluded", check, excludedCall { key }).await
}

/// `registration`'s vouch as `StandbyCheck.addVouch(candidate, nonce, expiry, signature, pqSignature)`. Anyone may send
/// it for `candidate`'s promotable key.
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

/// Whether `e` is a read the contract reverted.
pub(super) fn reverted(e: &anyhow::Error) -> bool {
    format!("{e:#}").contains("revert")
}
