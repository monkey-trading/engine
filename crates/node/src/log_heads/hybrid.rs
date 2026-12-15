//! A log head's pair of signatures. The ML-DSA-65 half signs the head's digest under `engine.hybrid.v1`, as every
//! hybrid signature's does; the ECDSA half signs the digest bound to the ML-DSA half's keccak-256
//! (`hybrid_head_digest`, `LogHeads.hybridHeadDigest`), so the pair is the signer's as a whole and no one without the
//! ECDSA key can post, relay or prove a head with another ML-DSA half. A head whose ML-DSA half fails therefore had
//! its ECDSA half forged too.

use alloy::primitives::{Address, B256, keccak256};
use anyhow::{Context as _, ensure};
use engine_wire::Signer;

use crate::log::CheckpointDomain;
use crate::log_heads::{Head, HeadV2};
use crate::tee::{EnclaveKey, HybridSignature};

/// The domain the ECDSA half's bound digest starts with.
const DOMAIN: &[u8] = b"engine.log-head.hybrid.v1";

/// The digest a head's ECDSA half signs: `digest` bound to `pq_hash`, the keccak-256 of its ML-DSA half, as
/// `LogHeads.hybridHeadDigest` computes it.
pub(crate) fn hybrid_head_digest(digest: [u8; 32], pq_hash: [u8; 32]) -> [u8; 32] {
    keccak256([DOMAIN, &digest, &pq_hash].concat()).0
}

/// An ML-DSA signature as a call carries it: the bytes its base64 encodes.
/// Error cases:
/// - `pq` is not standard base64
pub(crate) fn pq_bytes(pq: &str) -> anyhow::Result<Vec<u8>> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.decode(pq).context("an ML-DSA signature is not base64")
}

/// The keccak-256 of the ML-DSA half `pq` (base64) as a call carries it, which `LogHeads` stores and emits.
/// Error cases:
/// - `pq` is not standard base64
pub(crate) fn pq_hash(pq: &str) -> anyhow::Result<[u8; 32]> {
    Ok(keccak256(pq_bytes(pq)?).0)
}

/// Checks that `ecdsa` (`0x` hex) and `pq` (base64) are `signer`'s pair over a head of digest `digest`: the ECDSA
/// half, first, over the digest bound to `pq`, then the ML-DSA half over the digest. A signer that carries no
/// ML-DSA key, an identity configured for the alpha deployment, whose release signs a head with ECDSA alone, is held
/// to an ECDSA half over the digest itself, and `pq` is not read.
/// Error cases:
/// - the ECDSA half is malformed or not the signer's over the bound digest, or over the digest for a classical signer
/// - `pq` is not the signer's ML-DSA signature over `digest`
pub(crate) fn verify(signer: &Signer, digest: [u8; 32], ecdsa: &str, pq: &str) -> anyhow::Result<()> {
    let Some(key) = signer.pq_key() else { return ecdsa_half(signer, digest, ecdsa) };
    ecdsa_half(signer, hybrid_head_digest(digest, pq_hash(pq)?), ecdsa)
        .context("the ECDSA half does not cover the head bound to its ML-DSA half")?;
    engine_wire::verify_pq(key, &digest, pq).context("a head's ML-DSA half is not the signer's")
}

/// Checks that `ecdsa` (`0x` hex) is `signer`'s ECDSA signature over `digest`.
/// Error cases:
/// - it is malformed, or another key's
fn ecdsa_half(signer: &Signer, digest: [u8; 32], ecdsa: &str) -> anyhow::Result<()> {
    let signature: engine_core::eip712::Signature = ecdsa.parse().context("a head's ECDSA half")?;
    let recovered = engine_core::eip712::recover(&engine_core::eip712::B256::from(digest), &signature);
    ensure!(recovered.is_some_and(|address| address.0 == signer.address()), "a head's ECDSA half is not the signer's");
    Ok(())
}

/// The enclave key's pair over `head`, a v2 log head, for `domain` under signer `epoch` (`EnclaveKey::sign_log_head`).
/// Error cases:
/// - the ML-DSA half fails to sign
pub(super) fn sign_v2(
    key: &EnclaveKey,
    head: &HeadV2,
    domain: CheckpointDomain,
    epoch: u64,
) -> anyhow::Result<HybridSignature> {
    key.sign_log_head(head.digest(domain.chain_id, Address::from(domain.vault.0), epoch))
}

/// The enclave key's pair over `head`, a v1 log head extending `parent` (`None` for the first post of the signer
/// epoch), for `domain` under signer `epoch` (`EnclaveKey::sign_log_head`).
/// Error cases:
/// - the ML-DSA half fails to sign
pub(super) fn sign_v1(
    key: &EnclaveKey,
    head: Head,
    parent: Option<Head>,
    domain: CheckpointDomain,
    epoch: u64,
) -> anyhow::Result<HybridSignature> {
    let (parent_seq, parent_link) = parent.map_or((0, B256::ZERO), |parent| (parent.seq, parent.link));
    let digest = crate::tee::log_head_digest(
        domain.chain_id,
        &domain.vault.0,
        epoch,
        head.seq,
        &head.link.0,
        parent_seq,
        &parent_link.0,
    );
    key.sign_log_head(digest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tee::EnclaveKey;

    fn signer(key: &EnclaveKey) -> Signer {
        Signer::hybrid(key.address(), key.pq_public_key().clone())
    }

    #[test]
    fn the_bound_digest_packs_the_domain_the_digest_and_the_hash_in_the_contracts_order() {
        let (digest, pq_hash) = ([0x11; 32], [0x22; 32]);
        let packed = [&b"engine.log-head.hybrid.v1"[..], &[0x11; 32], &[0x22; 32]].concat();
        assert_eq!(hybrid_head_digest(digest, pq_hash), keccak256(packed).0);
        assert_ne!(hybrid_head_digest(digest, pq_hash), hybrid_head_digest(digest, [0x23; 32]));
        assert_ne!(hybrid_head_digest(digest, pq_hash), hybrid_head_digest([0x12; 32], pq_hash));
    }

    /// The enclave's pair verifies; the same ECDSA half with any other ML-DSA half, and either half under another
    /// head's digest, does not; a classical-only signer, the alpha's, takes an ECDSA half over the digest alone.
    #[test]
    fn a_head_pair_verifies_only_as_its_signer_bound_it() {
        let key = EnclaveKey::test_key();
        let digest = [0x5a; 32];
        let pair = key.sign_log_head(digest).unwrap();
        verify(&signer(&key), digest, &pair.ecdsa, &pair.pq).unwrap();
        let other = key.sign_log_head([0x5b; 32]).unwrap();
        for pq in [other.pq.as_str(), "", "not base64!"] {
            assert!(verify(&signer(&key), digest, &pair.ecdsa, pq).is_err(), "another ML-DSA half: {pq:.12}");
        }
        assert!(verify(&signer(&key), [0x5b; 32], &pair.ecdsa, &pair.pq).is_err(), "another head");
        let classical = Signer::classical_only(key.address());
        verify(&classical, digest, &key.sign_chained(digest), "").unwrap();
        assert!(verify(&classical, digest, &pair.ecdsa, &pair.pq).is_err(), "a bound ECDSA half is not the alpha's");
        assert!(verify(&signer(&key), digest, &key.sign_chained(digest), "").is_err(), "ECDSA alone for a hybrid key");
        let stranger = EnclaveKey::generate();
        assert!(verify(&signer(&stranger), digest, &pair.ecdsa, &pair.pq).is_err(), "another signer");
        // A forger of the ECDSA key alone binds another half: the ECDSA half passes and the ML-DSA half fails.
        let forged = key.sign_chained(hybrid_head_digest(digest, pq_hash(&other.pq).unwrap()));
        let refused = verify(&signer(&key), digest, &forged, &other.pq).unwrap_err();
        assert!(format!("{refused:#}").contains("ML-DSA half"), "{refused:#}");
    }
}
