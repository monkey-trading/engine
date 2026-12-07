use libcrux_ml_dsa::ml_dsa_65 as libcrux;
use ml_dsa::{ExpandedSigningKey, Seed};
use proptest::prelude::*;

use super::*;

/// A signature by the key whose id the verifier holds verifies, over that digest alone; a signature by another
/// key, or under another key's id, does not.
#[test]
fn only_the_key_whose_id_is_held_verifies_over_its_digest() {
    let (key, other) = (TestPq::new(0x51), TestPq::new(0x52));
    let digest = B256::repeat_byte(0x07);
    let signed = key.auth(digest);
    assert!(signed.verifies(key.id(), digest));
    assert!(!signed.verifies(other.id(), digest), "under another key's id");
    assert!(!signed.verifies(key.id(), B256::repeat_byte(0x08)), "over another digest");
    let swapped = PqAuth { public_key: other.public_key(), ..signed.clone() };
    assert!(!swapped.verifies(other.id(), digest), "another key's id with this key's signature");
    let mut altered = signed.signature.as_bytes().to_vec();
    altered[100] ^= 1;
    let altered = PqAuth { signature: PqSignature::from_bytes(&altered).unwrap(), ..signed };
    assert!(!altered.verifies(key.id(), digest), "an altered signature");
}

/// Even a verifier that accepts every signature verifies nothing under a key whose id is not the one held.
#[test]
fn an_always_true_verifier_still_needs_the_held_key() {
    struct AlwaysTrue;
    impl PqVerifier for AlwaysTrue {
        fn verify(&self, _: &PqPublicKey, _: &[u8], _: &PqSignature) -> bool {
            true
        }
    }
    let (key, other) = (TestPq::new(0x51), TestPq::new(0x52));
    let digest = B256::repeat_byte(0x07);
    assert!(key.auth(digest).verifies_with(&AlwaysTrue, key.id(), digest));
    assert!(!key.auth(digest).verifies_with(&AlwaysTrue, other.id(), digest));
}

/// The ML-DSA half signs `engine.hybrid.v1 ‖ d`, so a signature over the bare digest does not verify.
#[test]
fn the_half_signs_the_tagged_digest() {
    let key = TestPq::new(0x51);
    let digest = B256::repeat_byte(0x07);
    let bare = key.secret.sign_deterministic(digest.as_slice(), &[]).unwrap();
    let auth = PqAuth { public_key: key.public_key(), signature: PqSignature::from_bytes(&bare.encode()).unwrap() };
    assert!(!auth.verifies(key.id(), digest));
    assert_eq!(&pq_message(digest)[..16], b"engine.hybrid.v1");
}

/// Keys and signatures travel as canonical standard base64 of their exact lengths.
#[test]
fn keys_and_signatures_round_trip_as_canonical_base64_of_their_lengths() {
    let key = TestPq::new(0x51);
    let auth = key.auth(B256::repeat_byte(0x07));
    let json = serde_json::to_string(&auth).unwrap();
    assert_eq!(serde_json::from_str::<PqAuth>(&json).unwrap(), auth);
    let short =
        serde_json::json!({ "public_key": BASE64.encode([0u8; 1951]), "signature": BASE64.encode([0u8; 3309]) });
    assert!(serde_json::from_value::<PqAuth>(short).is_err(), "a short key");
    let long = serde_json::json!({ "public_key": BASE64.encode([0u8; 1952]), "signature": BASE64.encode([0u8; 3310]) });
    assert!(serde_json::from_value::<PqAuth>(long).is_err(), "a long signature");
    let unpadded = BASE64.encode([0u8; 1952]).trim_end_matches('=').to_owned();
    let unpadded = serde_json::json!({ "public_key": unpadded, "signature": BASE64.encode([0u8; 3309]) });
    assert!(serde_json::from_value::<PqAuth>(unpadded).is_err(), "base64 without its padding");
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    /// RustCrypto's verifier and libcrux, whose arithmetic is formally verified, accept each other's signatures
    /// and refuse the same altered ones, under one key from one seed.
    #[test]
    fn the_verifier_agrees_with_libcrux(
        seed in any::<[u8; 32]>(),
        digest in any::<[u8; 32]>(),
        randomness in any::<[u8; 32]>(),
        flip in any::<(u16, u8)>(),
    ) {
        let digest = B256::from(digest);
        let key = TestPq { secret: ExpandedSigningKey::from_seed(&Seed::from(seed)) };
        let oracle = libcrux::generate_key_pair(seed);
        let public_key = key.public_key();
        prop_assert_eq!(public_key.as_bytes(), oracle.verification_key.as_slice());
        let ours = key.auth(digest).signature.as_bytes().to_vec();
        let theirs = libcrux::sign(&oracle.signing_key, &pq_message(digest), &[], randomness).unwrap().as_slice().to_vec();
        let mut altered = ours.clone();
        let at = usize::from(flip.0) % altered.len();
        altered[at] ^= 1 << (flip.1 % 8);
        for (what, signature, valid) in [("ours", ours, true), ("libcrux's", theirs, true), ("an altered", altered, false)] {
            let auth = PqAuth { public_key: key.public_key(), signature: PqSignature::from_bytes(&signature).unwrap() };
            let oracle_verdict = libcrux::verify(
                &oracle.verification_key,
                &pq_message(digest),
                &[],
                &libcrux::MLDSA65Signature::new(signature.try_into().unwrap()),
            );
            prop_assert_eq!(auth.verifies(key.id(), digest), valid, "RustCrypto on {} signature", what);
            prop_assert_eq!(oracle_verdict.is_ok(), valid, "libcrux on {} signature", what);
        }
    }
}

// ── Helpers ──

/// An ML-DSA-65 key whose seed is 32 bytes of one value, signing by FIPS 204's deterministic variant.
struct TestPq {
    secret: ExpandedSigningKey<MlDsa65>,
}

impl TestPq {
    fn new(byte: u8) -> Self {
        Self { secret: ExpandedSigningKey::from_seed(&Seed::from([byte; 32])) }
    }

    fn public_key(&self) -> PqPublicKey {
        PqPublicKey::from_bytes(&self.secret.verifying_key().encode()).unwrap()
    }

    fn id(&self) -> B256 {
        self.public_key().key_id()
    }

    fn auth(&self, digest: B256) -> PqAuth {
        let signature = self.secret.sign_deterministic(&pq_message(digest), &[]).unwrap();
        PqAuth { public_key: self.public_key(), signature: PqSignature::from_bytes(&signature.encode()).unwrap() }
    }
}
