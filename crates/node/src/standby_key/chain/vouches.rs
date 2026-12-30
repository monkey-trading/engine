//! This module reads the vouches that the schedule's `StandbyCheck` stores for each standby key. A key may hold a root
//! vouch from the vault's timelock, and the signer epochs that vouched for it. A key without a root vouch rests only
//! on those epochs that no strike has marked. A check with no `vouchesOf` reverts these reads, and they then report
//! nothing.

use alloy::primitives::{Address, Bytes};
use alloy::sol;
use alloy::sol_types::SolCall;
use anyhow::Context;
use engine_core::types::AccountId;
use futures_util::{StreamExt, TryStreamExt, stream};

use super::{AgreedBlock, StandbyDomain, call};
use crate::standby_key::vouch::StandbyRegistration;

/// The most keys whose vouches are read at the same time when the set's keys are read. It is eight, the same as the
/// number of members read at the same time (`MEMBER_READS`). A set at the member limit then reads in about thirteen
/// rounds.
const KEY_READS: usize = 8;

// As the schedule and its check declare them once the check stores each key's vouches. An older schedule deployed a
// check with none of these functions.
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

/// What a member's key needs so that it holds a vouch of the current signer epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Due {
    /// The current signer epoch.
    pub epoch: u64,
    /// The vault's current signer, the one voucher whose vouch stores that epoch.
    pub signer: Address,
    /// The schedule's standby check, which the vouch goes to.
    pub check: Address,
}

/// The schedule's standby check at `block`.
/// Error cases:
/// - the read fails
pub(crate) async fn check_address(block: &impl AgreedBlock, domain: &StandbyDomain) -> anyhow::Result<Address> {
    call(block, "standby_check", domain.schedule, standbyCheckCall {}).await
}

/// The vouches that standby key `key` holds at `block`, read from `check`. `None` when the check has no `vouchesOf`,
/// so the read reverts.
/// Error cases:
/// - the read fails for another reason, or its return does not decode
pub(crate) async fn vouches(
    block: &impl AgreedBlock,
    check: Address,
    key: AccountId,
) -> anyhow::Result<Option<Vouches>> {
    let data = vouchesOfCall { key: Address::from(key.0) }.abi_encode().into();
    let Some(out) = block.call_or_revert("standby_vouches", check, data).await? else { return Ok(None) };
    let held = vouchesOfCall::abi_decode_returns(&out).context("decoding standby_vouches")?;
    Ok(Some(Vouches { root: held.root, epochs: held.epochs }))
}

/// Returns whether `vouches` rest on more than signer epoch `epoch` at `block`. A root vouch counts. So does another
/// epoch that no strike has marked (`CheckpointStore.epochStruck`).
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
/// it holds one, while the vault has no signer to vouch, and when the check has no `vouchesOf`.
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

/// The current signer epoch at `block`, and how many of `keys` rest on more than it (`rest_beyond`). The keys are read
/// `KEY_READS` at a time. `None` when the check has no `vouchesOf`, which a read of no key's vouches finds whatever
/// `keys` holds.
/// Error cases:
/// - a read fails
pub(crate) async fn rest_beyond_epoch(
    block: &impl AgreedBlock,
    domain: &StandbyDomain,
    keys: &[AccountId],
) -> anyhow::Result<Option<(u64, usize)>> {
    let epoch = call(block, "standby_signer_epoch", domain.vault, super::signerEpochCall {}).await?;
    let check = check_address(block, domain).await?;
    if vouches(block, check, AccountId([0; 20])).await?.is_none() {
        return Ok(None);
    }
    let rests = |key: AccountId| async move {
        let held = vouches(block, check, key).await?.unwrap_or_default();
        rest_beyond(block, domain, &held, epoch).await
    };
    let read: Vec<bool> = stream::iter(keys.iter().copied()).map(rests).buffered(KEY_READS).try_collect().await?;
    Ok(Some((epoch, read.into_iter().filter(|rests| *rests).count())))
}

/// Returns whether `check` never promotes standby key `key` at `block` (`StandbyCheck.excluded`). `None` when the check
/// has no `excluded`, so the read reverts.
/// Error cases:
/// - the read fails for another reason, or its return does not decode
pub(super) async fn check_excludes(
    block: &impl AgreedBlock,
    check: Address,
    key: Address,
) -> anyhow::Result<Option<bool>> {
    let data = excludedCall { key }.abi_encode().into();
    let Some(out) = block.call_or_revert("standby_excluded", check, data).await? else { return Ok(None) };
    Ok(Some(excludedCall::abi_decode_returns(&out).context("decoding standby_excluded")?))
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
