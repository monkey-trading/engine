//! X-Wing's bytes, pinned: a vector recorded once from this build, which every later build must open the same way.

use hpke::{Deserializable, Kem, Serializable};
use sha2::{Digest as _, Sha256};

use super::*;

/// One X-Wing HPKE vector in this suite: a private key's 32-byte seed, its public key's SHA-256, and an encapsulation
/// and ciphertext that open to the plaintext under the info and aad. Recorded once from `hpke` 0.15.1 over `x-wing`
/// 0.1.1 and `ml-kem` 0.3.3, with a fresh encapsulation, by sealing the plaintext to the seed's public key.
#[derive(serde::Deserialize)]
struct Vector {
    seed: String,
    public_key_sha256: String,
    info: String,
    aad: String,
    encapped_key: String,
    ciphertext: String,
    plaintext: String,
}

fn bytes(text: &str) -> Vec<u8> {
    hex::decode(text).expect("hex")
}

/// A dependency update that changes X-Wing's key expansion, its combiner or the suite's KDF or AEAD fails here, as it
/// would fail the next handover between a release built before it and one after: such a change needs new tags and a
/// new KEM in the challenge (`kem`'s module doc).
#[test]
fn x_wing_opens_its_recorded_vector() {
    let vector: Vector = serde_json::from_str(include_str!("x_wing_vector.json")).expect("the vector parses");
    let secret = <Kx as Kem>::PrivateKey::from_bytes(&bytes(&vector.seed)).expect("a 32-byte seed");
    let public = <Kx as Kem>::sk_to_pk(&secret).to_bytes();
    assert_eq!(hex::encode(Sha256::digest(public)), vector.public_key_sha256, "the seed expands to another key");
    let (encapped, ciphertext) = (bytes(&vector.encapped_key), bytes(&vector.ciphertext));
    let (info, aad) = (bytes(&vector.info), bytes(&vector.aad));
    let opened = open_in::<Kx>(&info, &secret, &aad, &encapped, &ciphertext).expect("the recorded vector opens");
    assert_eq!(opened, bytes(&vector.plaintext));
    let mut tampered = encapped.clone();
    tampered[0] ^= 1;
    assert!(open_in::<Kx>(&info, &secret, &aad, &tampered, &ciphertext).is_err(), "an altered encapsulation opened");
}

/// Only a classical request's refusal says where its format came from: an X-Wing refusal reads as the holder gave it.
#[test]
fn only_a_classical_requests_refusal_hints_at_an_altered_challenge() {
    let refusal = || anyhow::anyhow!("the predecessor keeps its keys: no admission names this enclave's standby key");
    let x_wing = format!("{:#}", Format::XWing.refused(refusal()));
    assert_eq!(x_wing, format!("{:#}", refusal()));
    let classical = format!("{:#}", Format::Classical.refused(refusal()));
    assert!(classical.starts_with("this successor asked in the format before X-Wing"), "{classical}");
    assert!(classical.contains("if that holder runs X-Wing, the host altered its challenge"), "{classical}");
    assert!(classical.ends_with(&format!("{:#}", refusal())), "{classical}");
}
