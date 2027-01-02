//! The ML-DSA-65 implementations agree: AWS-LC, which signs in the enclave; RustCrypto's `ml-dsa`,
//! which every verifier runs (`engine_wire`); and libcrux, whose arithmetic is formally verified, as
//! an oracle. Each derives the same public key from a seed, and each verifier accepts the others'
//! signatures and refuses the same altered ones.

use libcrux_ml_dsa::ml_dsa_65 as libcrux;
use proptest::prelude::*;

use super::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn every_implementation_derives_one_key_and_accepts_and_refuses_the_same_signatures(
        seed in any::<[u8; 32]>(),
        digest in any::<[u8; 32]>(),
        flip in any::<(u16, u8)>(),
        randomness in any::<[u8; 32]>(),
    ) {
        let key = EnclaveKey::from_secrets(&[0x43; 32], &seed, [0x43; 32], &[0x43; 32]).unwrap();
        let rust_crypto = ml_dsa::ExpandedSigningKey::<ml_dsa::MlDsa65>::from_seed(&ml_dsa::Seed::from(seed));
        let oracle = libcrux::generate_key_pair(seed);
        prop_assert_eq!(key.pq_public_key().as_bytes(), &rust_crypto.verifying_key().encode()[..]);
        prop_assert_eq!(key.pq_public_key().as_bytes(), oracle.verification_key.as_slice());

        let message = engine_wire::pq_message(&digest);
        let signed = key.sign_hybrid(digest).unwrap();
        let enclave = decoded(&signed.pq);
        let by_oracle = libcrux::sign(&oracle.signing_key, &message, &[], randomness).unwrap().as_slice().to_vec();
        let mut altered = enclave.clone();
        let at = usize::from(flip.0) % altered.len();
        altered[at] ^= 1 << (flip.1 % 8);
        for (what, signature, valid) in [("the enclave's", &enclave, true), ("the oracle's", &by_oracle, true), ("an altered", &altered, false)] {
            let pq = engine_wire::encode_pq_signature(signature);
            let wire = engine_wire::verify_hybrid(&signer(&key), &digest, &signed.ecdsa, Some(&pq));
            let verdict = <[u8; engine_wire::PQ_SIGNATURE_BYTES]>::try_from(signature.as_slice())
                .ok()
                .map(libcrux::MLDSA65Signature::new)
                .map(|signature| libcrux::verify(&oracle.verification_key, &message, &[], &signature).is_ok());
            prop_assert_eq!(wire.is_ok(), valid, "RustCrypto on {} signature", what);
            prop_assert_eq!(verdict, Some(valid), "libcrux on {} signature", what);
        }
    }
}

// ── Helpers ──

/// `key`'s hybrid identity.
fn signer(key: &EnclaveKey) -> engine_wire::Signer {
    engine_wire::Signer::hybrid(key.address(), key.pq_public_key().clone())
}

/// The bytes of a base64 ML-DSA signature.
fn decoded(pq: &str) -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.decode(pq).expect("the signer writes base64")
}
