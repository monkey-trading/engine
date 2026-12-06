//! Known answers for the ML-DSA-65 check every verifier runs: RustCrypto's `ml-dsa`, called as
//! `engine_wire::verify_hybrid` calls it (the 1,952-byte key decoded, the signature parsed, then
//! FIPS 204's ML-DSA.Verify with the context), held to each recorded verdict, and libcrux, a second
//! implementation, held to the same ones. The vectors are test data, vendored unchanged or as stated:
//!
//! - `ml-dsa/wycheproof-mldsa_65_verify_test.json`: Wycheproof's ML-DSA-65 verify vectors, from
//!   <https://github.com/C2SP/wycheproof/blob/d5f724a21e449bbf8f142e032a6bf86884f2851c/testvectors_v1/mldsa_65_verify_test.json>,
//!   unchanged, SHA-256 `1ca235f61928421a173a171780beb00264ae9155dc33c52a11e1766cc7979034`.
//! - `ml-dsa/acvp-ml-dsa-65-sigver-pure.json`: NIST ACVP's FIPS 204 sigVer vectors, from
//!   <https://github.com/usnistgov/ACVP-Server/blob/c719d09ba78c58c8a2083f0967c23fafb2e088bc/gen-val/json-files/ML-DSA-sigVer-FIPS204/internalProjection.json>
//!   (SHA-256 `4854f7925098fab1a5d934ad9d18c7173588257fded326749977630d5fe9173a`), cut to the ML-DSA-65
//!   external pure group by jq 1.7.1's `.testGroups |= map(select(.parameterSet == "ML-DSA-65" and
//!   .signatureInterface == "external" and .preHash == "pure"))`, SHA-256
//!   `a9edf2362f8cdcc1b438f2396b1aa6d46f7650862f9138187a20f953935d743f`.

use libcrux_ml_dsa::ml_dsa_65::{self as libcrux, MLDSA65Signature, MLDSA65VerificationKey};
use ml_dsa::{EncodedVerifyingKey, MlDsa65, VerifyingKey};
use serde::Deserialize;

const WYCHEPROOF: &str = include_str!("ml-dsa/wycheproof-mldsa_65_verify_test.json");
const ACVP: &str = include_str!("ml-dsa/acvp-ml-dsa-65-sigver-pure.json");

#[derive(Deserialize)]
struct Wycheproof {
    #[serde(rename = "testGroups")]
    groups: Vec<WycheproofGroup>,
}

#[derive(Deserialize)]
struct WycheproofGroup {
    #[serde(rename = "publicKey")]
    public_key: String,
    tests: Vec<WycheproofTest>,
}

#[derive(Deserialize)]
struct WycheproofTest {
    #[serde(rename = "tcId")]
    id: u32,
    msg: String,
    #[serde(default)]
    ctx: String,
    sig: String,
    result: String,
}

#[derive(Deserialize)]
struct Acvp {
    #[serde(rename = "testGroups")]
    groups: Vec<AcvpGroup>,
}

#[derive(Deserialize)]
struct AcvpGroup {
    tests: Vec<AcvpTest>,
}

#[derive(Deserialize)]
struct AcvpTest {
    #[serde(rename = "tcId")]
    id: u32,
    pk: String,
    message: String,
    context: String,
    signature: String,
    #[serde(rename = "testPassed")]
    passed: bool,
}

/// One verification and its recorded verdict.
struct Case {
    name: String,
    public_key: Vec<u8>,
    message: Vec<u8>,
    context: Vec<u8>,
    signature: Vec<u8>,
    valid: bool,
}

#[test]
fn every_wycheproof_vector_ends_as_recorded_under_both_verifiers() {
    let vectors: Wycheproof = serde_json::from_str(WYCHEPROOF).expect("the Wycheproof file parses");
    let cases: Vec<Case> = vectors
        .groups
        .iter()
        .flat_map(|group| {
            group.tests.iter().map(|test| Case {
                name: format!("Wycheproof {}", test.id),
                public_key: bytes(&group.public_key),
                message: bytes(&test.msg),
                context: bytes(&test.ctx),
                signature: bytes(&test.sig),
                valid: match test.result.as_str() {
                    "valid" => true,
                    "invalid" => false,
                    other => panic!("Wycheproof {}: result {other}", test.id),
                },
            })
        })
        .collect();
    assert_eq!(cases.len(), 210);
    check(&cases);
}

#[test]
fn every_acvp_vector_ends_as_recorded_under_both_verifiers() {
    let vectors: Acvp = serde_json::from_str(ACVP).expect("the ACVP file parses");
    let cases: Vec<Case> = vectors
        .groups
        .iter()
        .flat_map(|group| &group.tests)
        .map(|test| Case {
            name: format!("ACVP {}", test.id),
            public_key: bytes(&test.pk),
            message: bytes(&test.message),
            context: bytes(&test.context),
            signature: bytes(&test.signature),
            valid: test.passed,
        })
        .collect();
    assert_eq!(cases.len(), 15);
    check(&cases);
}

// ── Helpers ──

/// Requires each case to verify under both implementations exactly when it is recorded valid, and
/// both verdicts to occur.
fn check(cases: &[Case]) {
    for case in cases {
        assert_eq!(rust_crypto(case), case.valid, "{}: RustCrypto", case.name);
        assert_eq!(libcrux(case), case.valid, "{}: libcrux", case.name);
    }
    assert!(cases.iter().any(|case| case.valid) && cases.iter().any(|case| !case.valid));
}

/// RustCrypto's verdict, reached as `engine_wire`'s ML-DSA check reaches it.
fn rust_crypto(case: &Case) -> bool {
    let Ok(encoded) = EncodedVerifyingKey::<MlDsa65>::try_from(&case.public_key[..]) else { return false };
    let key = VerifyingKey::<MlDsa65>::decode(&encoded);
    ml_dsa::Signature::<MlDsa65>::try_from(&case.signature[..])
        .is_ok_and(|signature| key.verify_with_context(&case.message, &case.context, &signature))
}

/// libcrux's verdict.
fn libcrux(case: &Case) -> bool {
    let key = <[u8; 1952]>::try_from(&case.public_key[..]);
    let signature = <[u8; 3309]>::try_from(&case.signature[..]);
    let (Ok(key), Ok(signature)) = (key, signature) else { return false };
    let (key, signature) = (MLDSA65VerificationKey::new(key), MLDSA65Signature::new(signature));
    libcrux::verify(&key, &case.message, &case.context, &signature).is_ok()
}

/// The bytes hex `text` holds.
fn bytes(text: &str) -> Vec<u8> {
    hex::decode(text).expect("the vectors are hex")
}
