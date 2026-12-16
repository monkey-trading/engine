//! Hybrid signatures over what the enclave stores outside itself: daily snapshots, on its host's disk and in the
//! archive's bucket, and recovery caches, history heads and catalog heads, on its host's disk. Each artefact's digest
//! names its signer's PQ key id, both halves sign it (`EnclaveKey::sign_hybrid`), and the artefact carries the
//! signer's ML-DSA-65 public key, which a verifier takes only as the key of an id it holds from outside the artefact:
//! the vault's signer epoch, the enclave's own key, or a `[snapshots]` pin.

use anyhow::{Context, anyhow, ensure};
use engine_core::eip712::{self, B256, Signature};
use engine_core::types::AccountId;
use engine_wire::{PqPublicKey, Signer, verify_hybrid};
use serde::{Deserialize, Serialize};

use crate::tee::EnclaveKey;

/// A signer's hybrid identity as a verifier holds it before it reads an artefact: its address and its ML-DSA-65 key's
/// PQ key id. A zero id, the vault's record of a signer epoch a promotion began, asks for ECDSA alone, as the vault
/// checks that epoch's checkpoints: an audit reports such an artefact so, and a start takes none.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignerPair {
    pub address: AccountId,
    pub pq_key_id: B256,
}

/// An artefact's signature: ECDSA as `0x` hex, and its signer's ML-DSA-65 public key and signature in base64.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StoredSignature {
    pub signature: String,
    pub pq_public_key: String,
    pub pq_signature: String,
}

impl SignerPair {
    /// Whether the pair asks for ECDSA alone.
    fn ecdsa_alone(&self) -> bool {
        self.pq_key_id == B256::ZERO
    }
}

impl EnclaveKey {
    /// This key's pair: its address and its ML-DSA-65 key's PQ key id.
    pub(crate) fn pair(&self) -> SignerPair {
        SignerPair { address: AccountId(self.address()), pq_key_id: B256::from(self.pq_public_key().key_id()) }
    }

    /// Both halves over the digest `digest` gives for this key's PQ key id, with the ML-DSA key the artefact carries.
    /// Error cases:
    /// - AWS-LC fails to sign, as on a failure of its random source
    pub(crate) fn sign_stored(&self, digest: impl FnOnce(B256) -> [u8; 32]) -> anyhow::Result<StoredSignature> {
        let key = self.pq_public_key();
        let signed = self.sign_hybrid(digest(B256::from(key.key_id())))?;
        Ok(StoredSignature { signature: signed.ecdsa, pq_public_key: key.to_base64(), pq_signature: signed.pq })
    }
}

/// Checks that `signed` is `expected`'s over the digest `digest` gives for the PQ key id of the key it carries: that
/// key must be the one `expected` names, ECDSA must recover `expected`'s address and ML-DSA verify under the key, or,
/// for a pair with a zero id, ECDSA alone.
/// Error cases:
/// - the carried key is no ML-DSA-65 key, or not the one `expected` names
/// - either half is malformed or is not `expected`'s
pub(crate) fn verify_stored(
    expected: SignerPair,
    digest: impl FnOnce(B256) -> [u8; 32],
    signed: &StoredSignature,
) -> anyhow::Result<()> {
    let (key, digest) = carried(signed, digest)?;
    let address = expected.address;
    if expected.ecdsa_alone() {
        let signer = Signer::classical_only(address.0);
        return verify_hybrid(&signer, &digest, &signed.signature, None).map_err(|e| anyhow!("{address}: {e}"));
    }
    let id = B256::from(key.key_id());
    ensure!(id == expected.pq_key_id, "it carries ML-DSA key id {id}, not {address}'s {}", expected.pq_key_id);
    verify_hybrid(&Signer::hybrid(address.0, key), &digest, &signed.signature, Some(&signed.pq_signature))
        .map_err(|e| anyhow!("{address}: {e}"))
}

/// The pin among `pins` that signed `signed` over the digest `digest` gives for the PQ key id of the key it carries:
/// the address its ECDSA half recovers with that id, under which both halves then verify.
/// Error cases:
/// - the carried key is no ML-DSA-65 key, or the ECDSA half is malformed or recovers no key
/// - the address it recovers, with the carried key's id, is no pin
/// - the ML-DSA half is malformed or does not verify under the carried key
pub(crate) fn verify_pinned(
    pins: &[SignerPair],
    digest: impl FnOnce(B256) -> [u8; 32],
    signed: &StoredSignature,
) -> anyhow::Result<SignerPair> {
    let (key, digest) = carried(signed, digest)?;
    let signature: Signature = signed.signature.parse().context("the ECDSA signature is malformed")?;
    let address = eip712::recover(&B256::from(digest), &signature).context("the ECDSA signature recovers no key")?;
    let pair = SignerPair { address, pq_key_id: B256::from(key.key_id()) };
    ensure!(pins.contains(&pair), "{address} with ML-DSA key id {} is not a pinned signer", pair.pq_key_id);
    verify_hybrid(&Signer::hybrid(address.0, key), &digest, &signed.signature, Some(&signed.pq_signature))
        .map_err(|e| anyhow!("{address}: {e}"))?;
    Ok(pair)
}

/// The ML-DSA key `signed` carries, and the digest `digest` gives for its id.
/// Error cases:
/// - the carried key is no ML-DSA-65 key in base64
fn carried(signed: &StoredSignature, digest: impl FnOnce(B256) -> [u8; 32]) -> anyhow::Result<(PqPublicKey, [u8; 32])> {
    let key = PqPublicKey::from_base64(&signed.pq_public_key).context("the carried ML-DSA key")?;
    let digest = digest(B256::from(key.key_id()));
    Ok((key, digest))
}

#[cfg(test)]
mod tests;
