//! The bundle a quote binds: v2 with the enclave's ML-DSA-65 key id, which the attestation serves
//! the key for, and v1, with the address alone, which no verifier takes.

use super::*;
use crate::{AttestationBundle, MOCK_QUOTE_MARKER, verify_mock_attestation};

#[test]
fn a_v2_bundle_binds_the_ml_dsa_key_and_verification_names_it() {
    let (chain, enclave, attestation) = fixtures();
    let collateral = collateral_of(&chain, &crl_revoking(&chain, &[]));
    let verified = verify(&attestation, &[release()], &collateral, now()).expect("the v2 quote verifies");
    assert_eq!(verified.pq_public_key, pq_key(0x5e));

    let key = pq_key(0x5e);
    let encoded = enclave.bundle.encode();
    assert_eq!(encoded.len(), 21 + 20 + 32 + 32 + 32);
    assert_eq!(&encoded[..21], b"engine.attestation.v2");
    assert_eq!(encoded[105..], key.key_id());
    assert_eq!(attestation.pq_public_key.as_deref(), Some(&key.to_base64()[..]));
}

#[test]
fn a_v1_bundle_is_refused_whatever_quotes_it() {
    let (chain, enclave, _) = fixtures();
    let classical = AttestationBundle { pq_public_key: None, ..enclave.bundle.clone() };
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
    let classical = AttestationBundle { pq_public_key: None, ..enclave.bundle };
    let quote = forged_report(&chain, LAUNCH_DIGEST, classical.report_data(), enclave.chip_id);
    let keyed = Attestation { pq_public_key: Some(pq_key(0x5e).to_base64()), ..super::attestation(&classical, &quote) };
    let err = verify(&keyed, &[release()], &collateral, now()).unwrap_err();
    assert!(format!("{err:#}").ends_with("the attestation serves an ML-DSA key, and its v1 bundle binds none"));
}

#[test]
fn every_field_and_the_bundle_version_change_the_report_data() {
    let base = enclave().bundle;
    let others = [
        ("ML-DSA key", AttestationBundle { pq_public_key: Some(pq_key(0x5f)), ..base.clone() }),
        ("version", AttestationBundle { pq_public_key: None, ..base.clone() }),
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
    let key = || base.pq_public_key.clone();
    assert!(AttestationBundle::decode(&encoded, key()).is_ok());
    let relabelled = [&b"engine.attestation.v1"[..], &encoded[21..]].concat();
    let unknown = [&b"engine.attestation.v3"[..], &encoded[21..]].concat();
    for (what, bytes, served) in [
        ("short", &encoded[..encoded.len() - 1], key()),
        ("long", &[&encoded[..], &[0]].concat()[..], key()),
        ("a v2 body under the v1 tag", &relabelled[..], None),
        ("an unknown tag", &unknown[..], key()),
    ] {
        assert!(AttestationBundle::decode(bytes, served).is_err(), "{what} decoded");
    }
}
