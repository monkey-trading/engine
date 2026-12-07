use k256::ecdsa::SigningKey;

use super::*;
use crate::hybrid::{PqPublicKey, PqSignature};

/// Under `Eip712` a request names the key its signature recovers to, the account's or any other,
/// and a signature that recovers none or a missing one is refused; under `Unsigned` only an
/// unsigned request passes, naming no one.
#[test]
fn a_requests_signer_is_the_key_its_signature_recovers_to() {
    let signed = ClientAuth::Eip712 { chain_id: 1, vault: AccountId([7; 20]) };
    let hash = |domain: &Eip712Domain, auth: &RequestAuth| {
        eip712::cancel_hash(domain, AccountId([1; 20]), 3, auth.nonce, auth.expires_at)
    };
    let key = SigningKey::from_slice(&[0x11; 32]).expect("a valid scalar");
    let unsigned = RequestAuth { nonce: 4, expires_at: 10, signature: Signature::ZERO, pq: None };
    let domain = signed.domain().expect("signed rules have a domain");
    let auth = RequestAuth { signature: eip712::sign(&key, &hash(&domain, &unsigned)), ..unsigned.clone() };
    assert_eq!(signed.signer(Some(&auth), hash), Ok(Some(eip712::address(key.verifying_key()))));
    let other = RequestAuth { nonce: 5, ..auth.clone() };
    let recovered = signed.signer(Some(&other), hash).expect("a well-formed signature recovers a key");
    assert_ne!(recovered, Some(eip712::address(key.verifying_key())), "over another digest, another key");
    assert_eq!(signed.signer(None, hash), Err(Reject::MissingSignature));
    assert_eq!(signed.signer(Some(&unsigned), hash), Err(Reject::InvalidSignature));
    assert_eq!(ClientAuth::Unsigned.signer(None, hash), Ok(None));
    assert_eq!(ClientAuth::Unsigned.signer(Some(&auth), hash), Err(Reject::InvalidSignature));
    // A request carrying an ML-DSA-65 part is refused, however its ECDSA signature reads: no account key has one.
    let public_key = PqPublicKey::from_bytes(&[1; 1952]).expect("1,952 bytes");
    let pq = Some(PqAuth { public_key, signature: PqSignature::from_bytes(&[1; 3309]).expect("3,309 bytes") });
    assert_eq!(signed.signer(Some(&RequestAuth { pq, ..auth }), hash), Err(Reject::InvalidSignature));
}
