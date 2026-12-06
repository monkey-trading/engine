//! What a member's other parts read of the operator's ML-DSA-65 key its followers hold (`HeldKeys`).

use engine_core::types::AccountId;
use engine_wire::PqPublicKey;

use crate::standby::operator_key::HeldKeys;
#[cfg(test)]
use crate::standby::operator_key::{Held, Keys};

/// The ML-DSA-65 key `keys` holds for `enclave`, checked as a follower takes it, which the member verifies the
/// enclave's other hybrid messages under, as its log-check questions (`log_check::answer`): `None` while it
/// holds none for that enclave. A held key of an earlier signer epoch of the same address only refuses a
/// message the new one signed, until the next stint takes the new key.
pub(crate) fn held_key(keys: &HeldKeys, enclave: AccountId) -> Option<PqPublicKey> {
    let keys = keys.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    keys.held.as_ref().filter(|held| held.enclave == enclave).map(|held| held.key.clone())
}

/// The enclave whose ML-DSA-65 key `keys` holds, with that key, checked as a follower took it: what a replica built
/// from the copy expects of that signer from the start (`Expect`).
pub(crate) fn held_expect(keys: &HeldKeys) -> Option<crate::standby::Expect> {
    let keys = keys.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    keys.held.as_ref().map(|held| (held.enclave, Some(held.key.clone())))
}

/// Keys holding `key` for `enclave`, as a member's followers hold it once they checked it: for tests of what
/// verifies under it.
#[cfg(test)]
pub(crate) fn held_for_test(enclave: AccountId, key: PqPublicKey) -> HeldKeys {
    let held = Held { enclave, epoch: 1, key, origin: "https://operator.test".into() };
    std::sync::Arc::new(std::sync::Mutex::new(Keys { held: Some(held), ..Keys::default() }))
}
