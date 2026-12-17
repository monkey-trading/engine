use std::cell::Cell;

use proptest::prelude::*;
use sha3::{Digest, Keccak256};

use super::*;
use crate::test_keys::TestKey;
use crate::{FRAME_TAG, RESPONSE_TAG};

const DIGEST: [u8; 32] = [0x5a; 32];

#[test]
fn a_pair_verifies_only_with_both_halves_under_the_identity() {
    let (key, other) = (TestKey::new(0x43), TestKey::new(0x44));
    let (ecdsa, pq) = (key.sign_ecdsa(DIGEST), key.sign_pq(DIGEST));
    assert_eq!(verify_hybrid(&key.signer(), &DIGEST, &ecdsa, Some(&pq)), Ok(()));

    let mut altered = BASE64.decode(&pq).unwrap();
    altered[0] ^= 1;
    let refused: [(&str, String, Option<String>, Error); 7] = [
        ("no ML-DSA half", ecdsa.clone(), None, Error::MissingPqSignature),
        ("an altered ML-DSA half", ecdsa.clone(), Some(encode_pq_signature(&altered)), Error::WrongPqSigner),
        (
            "an ML-DSA half swapped from another digest",
            ecdsa.clone(),
            Some(key.sign_pq([0x5b; 32])),
            Error::WrongPqSigner,
        ),
        ("another key's ML-DSA half", ecdsa.clone(), Some(other.sign_pq(DIGEST)), Error::WrongPqSigner),
        (
            "an ML-DSA half that is not base64",
            ecdsa.clone(),
            Some(format!("*{}", &pq[1..])),
            Error::MalformedPqSignature,
        ),
        ("a short ML-DSA half", ecdsa.clone(), Some(pq[4..].to_owned()), Error::MalformedPqSignature),
        // ECDSA runs first: a sound ML-DSA half cannot carry another key's ECDSA signature.
        ("another key's ECDSA half", other.sign_ecdsa(DIGEST), Some(pq.clone()), Error::WrongSigner),
    ];
    for (what, ecdsa, pq, error) in refused {
        assert_eq!(verify_hybrid(&key.signer(), &DIGEST, &ecdsa, pq.as_deref()), Err(error), "{what}");
    }
    // The ML-DSA half verifies only under the key the identity names, whatever the address.
    let other_pq = Signer::hybrid(key.address(), other.pq_public());
    assert_eq!(verify_hybrid(&other_pq, &DIGEST, &ecdsa, Some(&pq)), Err(Error::WrongPqSigner));
}

#[test]
fn the_ml_dsa_half_signs_the_tagged_digest_with_an_empty_context() {
    let key = TestKey::new(0x43);
    let ecdsa = key.sign_ecdsa(DIGEST);
    let message = pq_message(&DIGEST);
    assert_eq!((&message[..16], &message[16..]), (HYBRID_TAG, &DIGEST[..]));
    let signed = |message: &[u8], context: &[u8]| {
        encode_pq_signature(&key.pq.sign_deterministic(message, context).unwrap().encode())
    };
    for (what, pq) in [("the bare digest", signed(&DIGEST, &[])), ("a non-empty context", signed(&message, b"engine"))]
    {
        assert_eq!(verify_hybrid(&key.signer(), &DIGEST, &ecdsa, Some(&pq)), Err(Error::WrongPqSigner), "{what}");
    }
    assert_eq!(verify_hybrid(&key.signer(), &DIGEST, &ecdsa, Some(&signed(&message, &[]))), Ok(()));
}

#[test]
fn the_ecdsa_half_alone_verifies_only_as_the_addresss_over_the_digest() {
    let (key, other) = (TestKey::new(0x43), TestKey::new(0x44));
    let ecdsa = key.sign_ecdsa(DIGEST);
    assert_eq!(verify_ecdsa(&key.address(), &DIGEST, &ecdsa), Ok(()));
    let refused = [
        ("another key's signature", other.sign_ecdsa(DIGEST), DIGEST, Error::WrongSigner),
        ("another digest", ecdsa.clone(), [0x5b; 32], Error::WrongSigner),
        ("no 0x", ecdsa[2..].to_owned(), DIGEST, Error::MalformedSignature),
    ];
    for (what, ecdsa, digest, error) in refused {
        assert_eq!(verify_ecdsa(&key.address(), &digest, &ecdsa), Err(error), "{what}");
    }
}

#[test]
fn the_stand_in_is_consulted_once_the_ecdsa_half_verifies() {
    // Without this, the property below could hold because the stand-in were never reached.
    let key = TestKey::new(0x43);
    let calls = Cell::new(0);
    let garbage = encode_pq_signature(&[0; PQ_SIGNATURE_BYTES]);
    let result = verify_with(&AlwaysTrue(&calls), &key.signer(), &DIGEST, &key.sign_ecdsa(DIGEST), Some(&garbage));
    assert_eq!((result, calls.get()), (Ok(()), 1));
}

proptest! {
    #[test]
    fn an_always_true_ml_dsa_check_cannot_pass_an_invalid_ecdsa_half(
        digest in any::<[u8; 32]>(),
        kind in 0..4u8,
        noise in proptest::collection::vec(any::<u8>(), 65),
        other_scalar in 1..=0xfe_u8,
        pq in proptest::option::of(".{0,4500}"),
    ) {
        let key = TestKey::new(0x43);
        let ecdsa = match kind {
            // Random bytes, half of them with a well-formed `v`.
            0 => {
                let mut bytes = noise.clone();
                if bytes[0] & 1 == 0 {
                    bytes[64] = 27 + (bytes[1] & 1);
                }
                format!("0x{}", hex::encode(bytes))
            }
            // The signer's signature over another digest.
            1 => {
                let mut other = digest;
                other[usize::from(noise[0] % 32)] ^= 1 | noise[1];
                key.sign_ecdsa(other)
            }
            // Another key's signature over this digest.
            2 => {
                let other = TestKey::new(if other_scalar == 0x43 { 0x42 } else { other_scalar });
                other.sign_ecdsa(digest)
            }
            // The signer's signature over this digest with one bit flipped.
            _ => {
                let mut bytes = hex::decode(&key.sign_ecdsa(digest)[2..]).unwrap();
                bytes[usize::from(noise[0]) % 65] ^= 1 << (noise[1] % 8);
                format!("0x{}", hex::encode(bytes))
            }
        };
        let calls = Cell::new(0);
        let result = verify_with(&AlwaysTrue(&calls), &key.signer(), &digest, &ecdsa, pq.as_deref());
        prop_assert!(matches!(result, Err(Error::MalformedSignature | Error::WrongSigner)), "{result:?}");
        prop_assert_eq!(calls.get(), 0, "the ML-DSA check ran before the ECDSA check refused");
    }
}

#[test]
fn a_public_key_is_1952_bytes_named_by_its_keccak() {
    let key = TestKey::new(0x43).pq_public();
    assert_eq!(key.as_bytes().len(), PQ_PUBLIC_KEY_BYTES);
    assert_eq!(key.key_id(), <[u8; 32]>::from(Keccak256::digest(key.as_bytes())));
    assert_eq!(PqPublicKey::from_base64(&key.to_base64()), Ok(key.clone()));
    assert_eq!(PqPublicKey::from_base64(&format!("{}\n", key.to_base64())), Ok(key.clone()));
    assert_ne!(TestKey::new(0x44).pq_public().key_id(), key.key_id());
    let bytes = key.as_bytes();
    for (what, bad) in [("short", &bytes[1..]), ("empty", &[][..]), ("long", &[bytes, &[0]].concat()[..])] {
        assert_eq!(PqPublicKey::from_bytes(bad), Err(Error::MalformedPqKey), "{what}");
    }
    let text = key.to_base64();
    for bad in [format!("*{}", &text[1..]), format!("0x{}", hex::encode(bytes)), text[..text.len() - 4].to_owned()] {
        assert_eq!(PqPublicKey::from_base64(&bad), Err(Error::MalformedPqKey));
    }
}

#[test]
fn a_signature_decodes_to_its_3309_bytes_and_nothing_else_does() {
    let signature: Vec<u8> = (0..PQ_SIGNATURE_BYTES).map(|n| n as u8).collect();
    let text = encode_pq_signature(&signature);
    assert_eq!(decode_pq_signature(&text), Ok(signature.clone()));
    let short = encode_pq_signature(&signature[1..]);
    let long = encode_pq_signature(&[&signature[..], &[0]].concat());
    for bad in [short, long, format!("*{}", &text[1..]), format!("0x{}", hex::encode(&signature)), String::new()] {
        assert_eq!(decode_pq_signature(&bad), Err(Error::MalformedPqSignature));
    }
}

#[test]
fn the_hybrid_tag_is_no_other_digests_tag() {
    for tag in [RESPONSE_TAG, FRAME_TAG] {
        assert!(!HYBRID_TAG.starts_with(tag) && !tag.starts_with(HYBRID_TAG));
    }
}

// ── Helpers ──

/// An ML-DSA check that accepts every signature, counting its calls.
struct AlwaysTrue<'a>(&'a Cell<u32>);

impl PqVerifier for AlwaysTrue<'_> {
    fn verify(&self, _: &PqPublicKey, _: &[u8], _: &[u8]) -> bool {
        self.0.set(self.0.get() + 1);
        true
    }
}
