//! The enclave key's hybrid signature over a recovery cache's payload, under a domain of its own, which names its
//! signer's PQ key id (`tee::stored`).

use engine_core::eip712::B256;
use engine_core::types::AccountId;
use sha3::{Digest, Keccak256};

use crate::tee::{EnclaveKey, SignerPair, StoredSignature, verify_pinned};

/// Domain-separated authentication covers every byte, including replay facts and checkpoint offset, and the signer's
/// PQ key id.
pub(super) fn digest(chain_id: u64, vault: AccountId, payload: &[u8], pq_key_id: B256) -> [u8; 32] {
    let mut hash = Keccak256::new();
    hash.update(b"engine.snapshot.v4");
    hash.update(chain_id.to_be_bytes());
    hash.update(vault.0);
    hash.update(pq_key_id.0);
    hash.update(payload);
    hash.finalize().into()
}

/// The enclave key's hybrid signature over a cache's `payload` for the deployment of `chain_id` and `vault`.
/// Error cases:
/// - AWS-LC fails to sign, as on a failure of its random source
pub(super) fn sign(
    key: &EnclaveKey,
    chain_id: u64,
    vault: AccountId,
    payload: &str,
) -> anyhow::Result<StoredSignature> {
    key.sign_stored(|pq_key_id| digest(chain_id, vault, payload.as_bytes(), pq_key_id))
}

/// The pin among `pins` whose hybrid signature `signed` is over a cache's `payload` for the deployment of `chain_id`
/// and `vault`.
/// Error cases:
/// - as `tee::verify_pinned`
pub(super) fn verify(
    pins: &[SignerPair],
    (chain_id, vault): (u64, AccountId),
    payload: &str,
    signed: &StoredSignature,
) -> anyhow::Result<SignerPair> {
    verify_pinned(pins, |pq_key_id| digest(chain_id, vault, payload.as_bytes(), pq_key_id), signed)
}
