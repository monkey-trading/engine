use sha3::{Digest, Keccak256};

use super::*;

/// Each way an artefact's signature can be wrong is refused under its signer's pair, and only the genuine one
/// verifies; under a pair with a zero id, only its ECDSA half counts.
#[test]
fn a_stored_signature_verifies_only_as_its_signers_pair_on_both_halves() {
    let (key, other) = (EnclaveKey::test_key(), EnclaveKey::generate());
    let signed = key.sign_stored(digest).unwrap();
    let foreign = other.sign_stored(digest).unwrap();
    let alter = |field: &str| {
        let mut altered = signed.clone();
        match field {
            "ecdsa" => flip(&mut altered.signature),
            "pq" => flip(&mut altered.pq_signature),
            "key" => altered.pq_public_key = other.pq_public_key().to_base64(),
            "stripped" => altered.pq_signature.clear(),
            _ => altered.pq_public_key.truncate(100),
        }
        altered
    };
    let pair = key.pair();
    verify_stored(pair, digest, &signed).expect("the genuine signature verifies");
    for (case, refused) in [
        ("an altered ECDSA half", alter("ecdsa")),
        ("an altered ML-DSA half", alter("pq")),
        ("a stripped ML-DSA half", alter("stripped")),
        ("another key carried", alter("key")),
        ("a malformed key carried", alter("malformed")),
        ("another enclave's signature", foreign.clone()),
    ] {
        assert!(verify_stored(pair, digest, &refused).is_err(), "{case} verifies");
    }
    // The other key's own pair does not take this key's signature, nor this pair its signature under its address.
    assert!(verify_stored(other.pair(), digest, &signed).is_err());
    let borrowed = SignerPair { address: pair.address, pq_key_id: other.pair().pq_key_id };
    assert!(verify_stored(borrowed, digest, &foreign).is_err(), "another key's halves under this address");

    // A zero id checks the ECDSA half alone: an altered ML-DSA half passes, an altered ECDSA half does not.
    let classical = SignerPair { pq_key_id: B256::ZERO, ..pair };
    verify_stored(classical, digest, &alter("pq")).expect("a zero id reads no ML-DSA half");
    assert!(verify_stored(classical, digest, &alter("ecdsa")).is_err(), "a zero id still needs ECDSA");
    assert!(verify_stored(SignerPair { pq_key_id: B256::ZERO, ..other.pair() }, digest, &signed).is_err());
}

/// A pinned artefact names the pin that signed it, and only a pin of its address and its carried key's id does.
#[test]
fn a_pinned_signature_names_its_pin_and_no_other() {
    let (key, other) = (EnclaveKey::test_key(), EnclaveKey::generate());
    let signed = key.sign_stored(digest).unwrap();
    let pins = [other.pair(), key.pair()];
    assert_eq!(verify_pinned(&pins, digest, &signed).unwrap(), key.pair());
    let same_address = SignerPair { pq_key_id: other.pair().pq_key_id, ..key.pair() };
    for (case, pins) in [("no pin", vec![other.pair()]), ("its address under another key", vec![same_address])] {
        assert!(verify_pinned(&pins, digest, &signed).is_err(), "{case} verifies");
    }
    let mut altered = signed.clone();
    flip(&mut altered.pq_signature);
    assert!(verify_pinned(&pins, digest, &altered).is_err(), "an altered ML-DSA half verifies");
    let mut swapped = signed;
    swapped.pq_public_key = other.pq_public_key().to_base64();
    assert!(verify_pinned(&pins, digest, &swapped).is_err(), "another pin's key carried verifies");
}

// ── Helpers ──

/// The digest a test artefact signs: its bytes and the key id, as each artefact's digest names it.
fn digest(id: B256) -> [u8; 32] {
    let mut hash = Keccak256::new();
    hash.update(b"a stored artefact");
    hash.update(id.0);
    hash.finalize().into()
}

/// `text` with its tenth character changed to another hex and base64 digit.
fn flip(text: &mut String) {
    let changed = if text.as_bytes()[10] == b'1' { "2" } else { "1" };
    text.replace_range(10..11, changed);
}
