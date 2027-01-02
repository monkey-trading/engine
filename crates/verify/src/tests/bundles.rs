//! The bundle a quote binds: v3 with the enclave's ML-DSA-65 key id and encryption key id, which the attestation
//! serves the keys for; v2, with the ML-DSA key id alone, which an earlier release attests; and v1, with the address
//! alone, which no verifier accepts.

use super::*;
use crate::{AttestationBundle, MOCK_QUOTE_MARKER, verify_mock_attestation};

#[test]
fn a_v3_bundle_binds_both_keys_and_verification_names_them() {
    let (chain, enclave, attestation) = fixtures();
    let collateral = collateral_of(&chain, &crl_revoking(&chain, &[]));
    let verified = verify(&attestation, &[release()], &collateral, now()).expect("the v3 quote verifies");
    assert_eq!(verified.pq_public_key, pq_key(0x5e));
    assert_eq!(verified.encryption_key, Some(encryption_key(0x5e)));

    let (key, encryption) = (pq_key(0x5e), encryption_key(0x5e));
    let encoded = enclave.bundle.encode();
    assert_eq!(encoded.len(), 21 + 20 + 32 + 32 + 32 + 32);
    assert_eq!(&encoded[..21], b"engine.attestation.v3");
    assert_eq!(encoded[105..137], key.key_id());
    assert_eq!(encoded[137..], encryption.key_id());
    assert_eq!(attestation.pq_public_key.as_deref(), Some(&key.to_base64()[..]));
    assert_eq!(attestation.encryption_key.as_deref(), Some(&encryption.to_base64()[..]));
    assert_eq!(verify_mock_attestation(&mock(&enclave.bundle)).unwrap().encryption_key, Some(encryption));
}

#[test]
fn a_v2_bundle_of_an_earlier_release_verifies_and_names_no_encryption_key() {
    let (chain, enclave, _) = fixtures();
    let earlier = AttestationBundle { encryption_key: None, ..enclave.bundle.clone() };
    let encoded = earlier.encode();
    assert_eq!((encoded.len(), &encoded[..21]), (137, &b"engine.attestation.v2"[..]));
    let quote = forged_report(&chain, LAUNCH_DIGEST, earlier.report_data(), enclave.chip_id);
    let served = attestation(&earlier, &quote);
    assert_eq!(served.encryption_key, None);
    let collateral = collateral_of(&chain, &crl_revoking(&chain, &[]));
    let verified = verify(&served, &[release()], &collateral, now()).expect("a v2 quote verifies");
    assert_eq!((verified.pq_public_key, verified.encryption_key), (pq_key(0x5e), None));
    assert_eq!(verify_mock_attestation(&mock(&earlier)).unwrap().encryption_key, None);
}

#[test]
fn a_v1_bundle_is_refused_whatever_quotes_it() {
    let (chain, enclave, _) = fixtures();
    let classical = AttestationBundle { pq_public_key: None, encryption_key: None, ..enclave.bundle.clone() };
    let encoded = classical.encode();
    assert_eq!((encoded.len(), &encoded[..21]), (105, &b"engine.attestation.v1"[..]));
    let quote = forged_report(&chain, LAUNCH_DIGEST, classical.report_data(), enclave.chip_id);
    let served = attestation(&classical, &quote);
    assert_eq!(served.pq_public_key, None);

    // A served v1 attestation of an address cannot drop its ML-DSA half: a quote that verifies, or a mock one,
    // vouches for it in vain.
    let collateral = collateral_of(&chain, &crl_revoking(&chain, &[]));
    let refusal = format!("{:#}", verify(&served, &[release()], &collateral, now()).expect_err("v1 verified"));
    let v1 = "the attestation is a v1 bundle, which binds no ML-DSA key, and no verifier takes one";
    assert_eq!(refusal, v1);
    let mock_quote = [MOCK_QUOTE_MARKER, &classical.report_data()[..]].concat();
    let mock = attestation(&classical, &mock_quote);
    assert_eq!(format!("{:#}", verify_mock_attestation(&mock).expect_err("a mock v1 read")), v1);
    let bundle = enclave.bundle;
    let hybrid = attestation(&bundle, &[MOCK_QUOTE_MARKER, &bundle.report_data()[..]].concat());
    assert_eq!(verify_mock_attestation(&hybrid).unwrap().pq_public_key, Some(pq_key(0x5e)));
}

#[test]
fn a_served_ml_dsa_key_must_be_the_one_the_bundle_binds() {
    let (chain, enclave, attestation) = fixtures();
    let collateral = collateral_of(&chain, &crl_revoking(&chain, &[]));
    let refusal = |served: Attestation| format!("{:#}", verify(&served, &[release()], &collateral, now()).unwrap_err());
    let stripped = Attestation { pq_public_key: None, ..attestation.clone() };
    assert!(refusal(stripped).ends_with("the bundle binds an ML-DSA key, and the attestation serves none"));
    let swapped = Attestation { pq_public_key: Some(pq_key(0x5f).to_base64()), ..attestation.clone() };
    assert!(refusal(swapped).contains("the served ML-DSA key is not the one the bundle binds"));
    let malformed = Attestation { pq_public_key: Some("0x00".into()), ..attestation.clone() };
    assert!(refusal(malformed).starts_with("the served ML-DSA key"));

    // A v1 bundle binds no key, so a key served beside it is refused rather than trusted.
    let classical = AttestationBundle { pq_public_key: None, encryption_key: None, ..enclave.bundle };
    let quote = forged_report(&chain, LAUNCH_DIGEST, classical.report_data(), enclave.chip_id);
    let keyed = Attestation { pq_public_key: Some(pq_key(0x5e).to_base64()), ..super::attestation(&classical, &quote) };
    let err = verify(&keyed, &[release()], &collateral, now()).unwrap_err();
    assert!(format!("{err:#}").ends_with("the attestation serves an ML-DSA key, and its bundle binds none"));
}

#[test]
fn a_served_encryption_key_must_be_the_one_the_bundle_binds() {
    let (chain, enclave, attestation) = fixtures();
    let collateral = collateral_of(&chain, &crl_revoking(&chain, &[]));
    let refusal = |served: Attestation| format!("{:#}", verify(&served, &[release()], &collateral, now()).unwrap_err());
    // A v3 bundle served without its encryption key, as a host that strips it to make clients send in the clear
    // would, is rejected rather than read as v2.
    let stripped = Attestation { encryption_key: None, ..attestation.clone() };
    assert!(refusal(stripped).ends_with("the bundle binds an encryption key, and the attestation serves none"));
    let swapped = Attestation { encryption_key: Some(encryption_key(0x5f).to_base64()), ..attestation.clone() };
    assert!(refusal(swapped).contains("the served encryption key is not the one the bundle binds"));
    let malformed = Attestation { encryption_key: Some("AAAA".into()), ..attestation.clone() };
    assert!(refusal(malformed).starts_with("the served encryption key"));

    // A v2 bundle binds no encryption key, so one served beside it is rejected rather than wrapped to.
    let earlier = AttestationBundle { encryption_key: None, ..enclave.bundle };
    let quote = forged_report(&chain, LAUNCH_DIGEST, earlier.report_data(), enclave.chip_id);
    let keyed =
        Attestation { encryption_key: Some(encryption_key(0x5e).to_base64()), ..super::attestation(&earlier, &quote) };
    let err = verify(&keyed, &[release()], &collateral, now()).unwrap_err();
    assert!(format!("{err:#}").ends_with("the attestation serves an encryption key, and its bundle binds none"));
}

#[test]
fn every_field_and_the_bundle_version_change_the_report_data() {
    let base = enclave().bundle;
    let others = [
        ("ML-DSA key", AttestationBundle { pq_public_key: Some(pq_key(0x5f)), ..base.clone() }),
        ("encryption key", AttestationBundle { encryption_key: Some(encryption_key(0x5f)), ..base.clone() }),
        ("version", AttestationBundle { encryption_key: None, ..base.clone() }),
        ("address", AttestationBundle { enclave_address: [0x5f; 20], ..base.clone() }),
    ];
    for (what, other) in others {
        assert_ne!(other.report_data(), base.report_data(), "a changed {what} left the report data unchanged");
    }
}

#[test]
fn a_bundle_of_the_wrong_length_or_tag_does_not_decode() {
    let base = enclave().bundle;
    let encoded = base.encode();
    let keys = || (base.pq_public_key.clone(), base.encryption_key.clone());
    let decode = |bytes: &[u8], (pq, encryption)| AttestationBundle::decode(bytes, pq, encryption);
    assert!(decode(&encoded, keys()).is_ok());
    let as_v2 = [&b"engine.attestation.v2"[..], &encoded[21..]].concat();
    let as_v1 = [&b"engine.attestation.v1"[..], &encoded[21..]].concat();
    let unknown = [&b"engine.attestation.v4"[..], &encoded[21..]].concat();
    for (what, bytes, served) in [
        ("short", &encoded[..encoded.len() - 1], keys()),
        ("long", &[&encoded[..], &[0]].concat()[..], keys()),
        ("a v3 body under the v2 tag", &as_v2[..], (base.pq_public_key.clone(), None)),
        ("a v3 body under the v1 tag", &as_v1[..], (None, None)),
        ("an unknown tag", &unknown[..], keys()),
    ] {
        assert!(decode(bytes, served).is_err(), "{what} decoded");
    }
}

// ── Helpers ──
/// Returns the mock attestation of `bundle`.
fn mock(bundle: &AttestationBundle) -> Attestation {
    attestation(bundle, &[MOCK_QUOTE_MARKER, &bundle.report_data()[..]].concat())
}
