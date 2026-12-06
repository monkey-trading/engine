//! The enclave key's signature over a recovery cache's payload, under a domain of its own.

use engine_core::types::AccountId;
use sha3::{Digest, Keccak256};

use crate::tee::EnclaveKey;

/// Domain-separated authentication covers every byte, including replay facts and checkpoint offset.
pub(super) fn digest(chain_id: u64, vault: AccountId, payload: &[u8]) -> [u8; 32] {
    let mut hash = Keccak256::new();
    hash.update(b"engine.snapshot.v3");
    hash.update(chain_id.to_be_bytes());
    hash.update(vault.0);
    hash.update(payload);
    hash.finalize().into()
}

/// The enclave key's signature over a cache's `payload` for the deployment of `chain_id` and `vault`.
#[expect(clippy::disallowed_methods, reason = "ECDSA alone until hybrid recovery artefacts (#1604)")]
pub(super) fn sign(key: &EnclaveKey, chain_id: u64, vault: AccountId, payload: &str) -> String {
    key.sign_digest(digest(chain_id, vault, payload.as_bytes()))
}
