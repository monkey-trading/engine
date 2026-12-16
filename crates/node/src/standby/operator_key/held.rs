//! What a member's other parts read of the operator's ML-DSA-65 key its followers hold (`HeldKeys`), and what its
//! restore reads of the vault.

use alloy::primitives::Address;
use anyhow::Context;
use engine_core::types::AccountId;
use engine_wire::PqPublicKey;

use crate::handover::assigned::call;

#[cfg(test)]
use crate::standby::operator_key::Keys;
use crate::standby::operator_key::{Held, HeldKeys};
use crate::standby_key::chain::{StandbyChain, checkpointSignerCall, signerEpochCall};
use crate::tee::keys::SealedOperatorKey;

/// The ML-DSA-65 key `keys` holds for `enclave`, checked as a follower takes it or handed over by this member (`seed`),
/// which the member verifies the enclave's other hybrid messages under, as its log-check questions
/// (`log_check::answer`): `None` while it holds none for that enclave. A held key of an earlier signer epoch of the
/// same address only refuses a message the new one signed, until the next stint takes the new key.
pub(crate) fn held_key(keys: &HeldKeys, enclave: AccountId) -> Option<PqPublicKey> {
    let keys = keys.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    keys.held.as_ref().filter(|held| held.enclave == enclave).map(|held| held.key.clone())
}

/// The enclave whose ML-DSA-65 key `keys` holds, with that key, checked as a follower took it or handed over by this
/// member (`seed`): what a replica built from the copy expects of that signer from the start (`Expect`).
pub(crate) fn held_expect(keys: &HeldKeys) -> Option<crate::standby::Expect> {
    let keys = keys.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    keys.held.as_ref().map(|held| (held.enclave, Some(held.key.clone())))
}

/// What `keys` holds, for the member to seal with its standby keys (`KeySet::held_operator_key`): none while they hold
/// nothing, or a key a mock member took, which it took under no signer epoch.
pub(crate) fn sealable(keys: &HeldKeys) -> Option<SealedOperatorKey> {
    let keys = keys.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let held = keys.held.as_ref().filter(|held| held.epoch > 0)?;
    Some(SealedOperatorKey { enclave: held.enclave, epoch: held.epoch, pq_public_key: held.key.to_base64() })
}

/// Holds `sealed` in `keys`, the key a follower of the member checked before a restart, as its standby keys sealed it,
/// while they hold nothing and the vault's signer epoch, `epoch`, has not moved past it, or only to the epoch the
/// member's own promotion opened, `promoted` saying the vault's signer in `epoch` is the member's standby key: a
/// promotion confirms the outgoing signer's key with it while the operator is down, and a stint follows an origin that
/// presents it at once, its quote checked in the background (`Attested::take`). Whether it held it.
/// Error cases:
/// - the sealed key is not 1,952 bytes of standard base64
pub(crate) fn restore(keys: &HeldKeys, sealed: &SealedOperatorKey, epoch: u64, promoted: bool) -> anyhow::Result<bool> {
    let promoting = promoted && sealed.epoch.checked_add(1) == Some(epoch);
    if sealed.epoch < epoch && !promoting {
        return Ok(false);
    }
    let key = PqPublicKey::from_base64(&sealed.pq_public_key).context("the sealed operator key")?;
    let mut keys = keys.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if keys.held.is_some() {
        return Ok(false);
    }
    // No origin's quote was checked in this process: the first origin that presents the key is rechecked.
    keys.held = Some(Held { enclave: sealed.enclave, epoch: sealed.epoch, key, origin: String::new() });
    Ok(true)
}

/// Holds in `keys` the ML-DSA-65 key this member handed over with the signer's keys, `key` for `enclave`, while the
/// vault's signer, read with its signer epoch as `vault`, is still that enclave, in that epoch: the successor holds
/// those keys, so a stint follows its origin at once, its quote checked in the background (`Attested::take`). A key
/// they already hold for that enclave and epoch stays, with the origin a check took it at; another is replaced, and as
/// no origin's quote was checked in this process, the first origin that presents the key is checked behind. Whether
/// the vault's signer let it hold the key.
pub(crate) fn seed(keys: &HeldKeys, vault: (AccountId, u64), (enclave, key): (AccountId, PqPublicKey)) -> bool {
    let (signer, epoch) = vault;
    if signer != enclave {
        return false;
    }
    let mut keys = keys.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    keys.leave(None);
    if !keys.held.as_ref().is_some_and(|held| (held.enclave, held.epoch, &held.key) == (enclave, epoch, &key)) {
        keys.held = Some(Held { enclave, epoch, key, origin: String::new() });
    }
    true
}

/// Holds in `keys` the key this member handed over, `handed`, under the vault's signer and signer epoch at the latest
/// block of `chain` a strict majority of the providers agrees on (`seed`). Whether the vault's signer let it.
/// Error cases:
/// - the providers have no quorum, or a read fails
pub(crate) async fn seed_handed(
    chain: &impl StandbyChain,
    vault: Address,
    keys: &HeldKeys,
    handed: (AccountId, PqPublicKey),
) -> anyhow::Result<bool> {
    Ok(seed(keys, signer_and_epoch(chain, vault).await?, handed))
}

/// The vault's signer and signer epoch at the latest block of `chain` a strict majority of the providers agrees on.
/// Error cases:
/// - the providers have no quorum, or a read fails
pub(crate) async fn signer_and_epoch(chain: &impl StandbyChain, vault: Address) -> anyhow::Result<(AccountId, u64)> {
    let block = chain.latest().await?;
    let signer = call(&block, "operator_key_signer", vault, checkpointSignerCall {}).await?;
    let epoch = call(&block, "operator_key_epoch", vault, signerEpochCall {}).await?;
    Ok((AccountId(signer.0.0), epoch))
}

/// Keys holding `key` for `enclave`, as a member's followers hold it once they checked it: for tests of what
/// verifies under it.
#[cfg(test)]
pub(crate) fn held_for_test(enclave: AccountId, key: PqPublicKey) -> HeldKeys {
    let held = Held { enclave, epoch: 1, key, origin: "https://operator.test".into() };
    std::sync::Arc::new(std::sync::Mutex::new(Keys { held: Some(held), ..Keys::default() }))
}

/// Keys holding `key` for `enclave`, the `operator_quote_unverified` episode of `origin` open: for tests of what ends
/// it.
#[cfg(test)]
pub(crate) fn unverified_for_test(enclave: AccountId, key: PqPublicKey, origin: &str) -> HeldKeys {
    let held = Held { enclave, epoch: 1, key, origin: "https://operator.test".into() };
    let keys = Keys { held: Some(held), unverified: Some(origin.to_owned()), ..Keys::default() };
    std::sync::Arc::new(std::sync::Mutex::new(keys))
}
