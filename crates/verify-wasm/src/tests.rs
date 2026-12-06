use engine_verify::fixtures::*;
use serde::Deserialize;

use super::*;

const VECTORS: &str = include_str!("../../wire/tests/vectors.json");

#[test]
fn an_attestation_verifies_against_a_manifest_list_and_names_the_release_and_window() {
    let (chain, enclave, attestation) = fixtures();
    let previous = release_toml()
        .replace("test-release-v1", "test-release-v0")
        .replace(&hex::encode([0x1d; 48]), &hex::encode([0x0d; 48]));
    let verified = verify_attestation(
        &serde_json::to_string(&attestation).unwrap(),
        vec![previous, release_toml()],
        &collateral(&chain),
        NOW_MS,
        Some(pem(&chain.ark)),
        None,
    )
    .unwrap();

    assert!(!verified.mock);
    assert_eq!(verified.release_name.as_deref(), Some("test-release-v1"));
    assert_eq!(verified.config_name.as_deref(), Some("node.toml"));
    assert_eq!(verified.enclave_address, format!("0x{}", "5e".repeat(20)));
    assert_eq!(verified.pq_public_key, Some(pq_key(0x5e).to_base64()));
    assert_eq!(verified.pq_key_id, Some(hex0x(&pq_key(0x5e).key_id())));
    assert_eq!(verified.tls_public_key_sha256, hex0x(&enclave.bundle.tls_public_key_sha256));
    // The fixture list runs 2024-01-01 to 2049-01-01, inside the certificates' window.
    assert_eq!(verified.valid_from_ms, Some(1_704_067_200_000.0));
    assert_eq!(verified.valid_until_ms, Some(2_493_072_000_999.0));
}

#[test]
fn a_v1_bundle_verifies_only_under_the_alpha_flag_and_names_no_ml_dsa_key() {
    let (chain, enclave, _) = fixtures();
    let classical = engine_verify::AttestationBundle { pq_public_key: None, ..enclave.bundle };
    let quote = forged_report(&chain, LAUNCH_DIGEST, classical.report_data(), enclave.chip_id);
    let served = serde_json::to_string(&attestation(&classical, &quote)).unwrap();
    let verified = verify_attestation(
        &served,
        vec![release_toml()],
        &collateral(&chain),
        NOW_MS,
        Some(pem(&chain.ark)),
        Some(true),
    )
    .unwrap();
    assert_eq!((verified.pq_public_key, verified.pq_key_id), (None, None));
    // Without the alpha's flag the same attestation is refused: the page's deployment decides.
    for flag in [None, Some(false)] {
        let refused =
            verify_attestation(&served, vec![release_toml()], &collateral(&chain), NOW_MS, Some(pem(&chain.ark)), flag);
        assert!(refused.err().is_some_and(|err| err.contains("configured for the alpha")), "{flag:?}");
    }
    assert_eq!(verified.enclave_address, format!("0x{}", "5e".repeat(20)));
}

#[test]
fn the_returned_window_is_exactly_the_milliseconds_that_verify() {
    let (chain, _enclave, attestation) = fixtures();
    // A list current for one day, 2027-06-01 to 2027-06-02, inside the certificates' window.
    let crl = crl_signed(&chain, &[], (2027, 6, 1), (2027, 6, 2), None);
    let collateral = String::from_utf8(collateral_of(&chain, &crl).to_json()).unwrap();
    let attestation = serde_json::to_string(&attestation).unwrap();
    let verify = |now_ms: f64| {
        verify_attestation(&attestation, vec![release_toml()], &collateral, now_ms, Some(pem(&chain.ark)), None)
    };
    let verified = verify(1_811_808_000_000.0 + 3_600_000.0).unwrap();
    let (from, until) = (verified.valid_from_ms.unwrap(), verified.valid_until_ms.unwrap());
    assert_eq!((from, until), (1_811_808_000_000.0, 1_811_894_400_999.0));
    for (now_ms, verifies) in [(from - 1.0, false), (from, true), (until, true), (until + 1.0, false)] {
        assert_eq!(verify(now_ms).is_ok(), verifies, "at {now_ms}");
    }
}

#[test]
fn an_attestation_fails_with_the_verifiers_message_and_without_the_extra_root() {
    let (chain, enclave, attestation) = fixtures();
    let mut mock_quote = engine_verify::MOCK_QUOTE_MARKER.to_vec();
    mock_quote.extend_from_slice(&enclave.bundle.report_data());
    let mock = serde_json::to_string(&engine_verify::fixtures::attestation(&enclave.bundle, &mock_quote)).unwrap();
    let real = serde_json::to_string(&attestation).unwrap();
    let verify = |attestation: &str, now_ms: f64, root: Option<String>| {
        verify_attestation(attestation, vec![release_toml()], &collateral(&chain), now_ms, root, None).err()
    };

    assert_eq!(
        verify(&mock, NOW_MS, Some(pem(&chain.ark))).as_deref(),
        Some(
            "the quote is not an SEV-SNP attestation report; a mock quote never verifies: \
             quote is 91 bytes, not the 1184 of an SEV-SNP attestation report"
        )
    );
    assert_eq!(verify(&real, NOW_MS, None).as_deref(), Some("chain root is not a pinned vendor root"));
    assert_eq!(verify(&real, f64::NAN, Some(pem(&chain.ark))).as_deref(), Some("nowMs is not a finite number"));
    // After the list's next update, 2049-01-01.
    assert_eq!(
        verify(&real, 2_493_072_001_000.0, Some(pem(&chain.ark))).as_deref(),
        Some("revocation list is expired")
    );
    let err =
        verify_attestation(&real, vec!["name = 1".into()], &collateral(&chain), NOW_MS, None, None).err().unwrap();
    assert!(err.starts_with("parsing manifest 0: "), "{err}");
}

#[test]
fn a_quote_is_held_to_the_cpu_models_its_manifest_lists_and_an_old_manifest_is_refused() {
    let (chain, enclave, attestation) = fixtures();
    let attestation = serde_json::to_string(&attestation).unwrap();
    let verify = |manifest: String| {
        verify_attestation(&attestation, vec![manifest], &collateral(&chain), NOW_MS, Some(pem(&chain.ark)), None).err()
    };
    let genoa = release_toml().replace(PRODUCT_NAME, "Genoa-B1").replace("model = 0xa0", "model = 0x11");
    assert_eq!(
        verify(genoa).as_deref(),
        Some("the quote's CPU, family 0x19 model 0xa0 stepping 0x02, is not a model the release accepts")
    );
    let below = release_toml().replace("microcode = 115", "microcode = 206");
    assert!(verify(below).unwrap().starts_with("the quote's reported TCB"));
    let format_1 = release_toml().replacen("format = 2\n", "", 1);
    let err = verify(format_1).unwrap();
    assert!(err.starts_with("parsing manifest 0: the release manifest names no format, so it is format 1"), "{err}");
    let quote = forged_report_at(&chain, 2, LAUNCH_DIGEST, enclave.bundle.report_data(), enclave.chip_id);
    let version_2 = serde_json::to_string(&engine_verify::fixtures::attestation(&enclave.bundle, &quote)).unwrap();
    let err =
        verify_attestation(&version_2, vec![release_toml()], &collateral(&chain), NOW_MS, Some(pem(&chain.ark)), None);
    assert!(err.err().unwrap().starts_with("the quote is a version 2 report"));
}

#[test]
fn reports_of_versions_5_and_6_verify_and_version_7_is_refused() {
    let enclave = enclave();
    let chain = test_chain(enclave.chip_id, REPORTED_TCB);
    let verify = |quote: &[u8]| {
        let attestation = serde_json::to_string(&engine_verify::fixtures::attestation(&enclave.bundle, quote)).unwrap();
        verify_attestation(&attestation, vec![release_toml()], &collateral(&chain), NOW_MS, Some(pem(&chain.ark)), None)
    };
    for version in [5, 6] {
        let quote = forged_report_at(&chain, version, LAUNCH_DIGEST, enclave.bundle.report_data(), enclave.chip_id);
        let verified = verify(&quote).unwrap_or_else(|err| panic!("version {version}: {err}"));
        assert_eq!(verified.release_name.as_deref(), Some("test-release-v1"), "version {version}");
    }
    let mut quote = forged_report_at(&chain, 6, LAUNCH_DIGEST, enclave.bundle.report_data(), enclave.chip_id);
    quote[0x00..0x04].copy_from_slice(&7u32.to_le_bytes());
    sign_report(&chain, &mut quote);
    assert_eq!(
        verify(&quote).err().as_deref(),
        Some(
            "the quote is not an SEV-SNP attestation report; a mock quote never verifies: \
             unsupported attestation report version 7, want 2 to 6"
        )
    );
}

#[test]
fn a_mock_attestation_reads_only_through_the_mock_entry_point_and_says_so() {
    let (_chain, enclave, attestation) = fixtures();
    let mut mock_quote = engine_verify::MOCK_QUOTE_MARKER.to_vec();
    mock_quote.extend_from_slice(&enclave.bundle.report_data());
    let mock = serde_json::to_string(&engine_verify::fixtures::attestation(&enclave.bundle, &mock_quote)).unwrap();

    let read = verify_mock_attestation(&mock).unwrap();
    assert!(read.mock);
    assert_eq!(
        (read.release_name, read.config_name, read.valid_from_ms, read.valid_until_ms),
        (None, None, None, None)
    );
    assert_eq!(read.enclave_address, hex0x(&enclave.bundle.enclave_address));
    assert_eq!(read.pq_public_key, Some(pq_key(0x5e).to_base64()));
    let real = serde_json::to_string(&attestation).unwrap();
    assert_eq!(
        verify_mock_attestation(&real).err().as_deref(),
        Some("the quote is not a mock quote for the report data")
    );
}

#[test]
fn every_response_vector_ends_as_recorded() {
    let vectors: Vectors = serde_json::from_str(VECTORS).unwrap();
    for v in &vectors.responses {
        let expected = vectors.expected(v.chain_id, &v.vault, &v.challenge);
        let result = verify_response(
            &expected,
            &v.method,
            &v.path_and_query,
            v.request_body.as_bytes(),
            v.status,
            Some(v.signature.clone()),
            v.pq_signature.clone(),
            Some(v.time_ms.to_string()),
            Some(v.head_seq.to_string()),
            Some(v.challenge.clone()),
            v.body.as_bytes(),
        );
        match (&v.error, result) {
            (None, Ok(verified)) => {
                assert_eq!(
                    (verified.status, verified.time_ms, verified.head_seq),
                    (v.status, v.time_ms as f64, v.head_seq)
                )
            }
            (Some(kind), Err(message)) => assert_eq!(message, message_of(kind, None), "{}", v.name),
            (expected, result) => panic!("{}: expected {expected:?}, got {:?}", v.name, result.err()),
        }
    }
}

#[test]
fn only_a_classical_only_signer_reads_a_response_without_its_ml_dsa_signature() {
    let vectors: Vectors = serde_json::from_str(VECTORS).unwrap();
    let v = vectors.responses.iter().find(|v| v.error.as_deref() == Some("missing_pq_signature")).unwrap();
    let verify = |expected: &ExpectedSigner| {
        verify_response(
            expected,
            &v.method,
            &v.path_and_query,
            v.request_body.as_bytes(),
            v.status,
            Some(v.signature.clone()),
            None,
            Some(v.time_ms.to_string()),
            Some(v.head_seq.to_string()),
            Some(v.challenge.clone()),
            v.body.as_bytes(),
        )
    };
    let refused = verify(&vectors.expected(v.chain_id, &v.vault, &v.challenge)).err();
    assert_eq!(refused, Some(message_of("missing_pq_signature", None)));
    let classical = ExpectedSigner::classical_only(&vectors.signer, v.chain_id, &v.vault, &v.challenge).unwrap();
    assert!(verify(&classical).is_ok());
}

#[test]
fn a_response_without_a_signature_header_or_with_another_challenge_echoed_is_refused() {
    let vectors: Vectors = serde_json::from_str(VECTORS).unwrap();
    let v = vectors.responses.iter().find(|v| v.error.is_none()).unwrap();
    let expected = vectors.expected(v.chain_id, &v.vault, &v.challenge);
    let verify = |signature: Option<&str>, time: Option<&str>, seq: Option<&str>, challenge: Option<&str>| {
        verify_response(
            &expected,
            &v.method,
            &v.path_and_query,
            v.request_body.as_bytes(),
            v.status,
            signature.map(str::to_owned),
            v.pq_signature.clone(),
            time.map(str::to_owned),
            seq.map(str::to_owned),
            challenge.map(str::to_owned),
            v.body.as_bytes(),
        )
        .err()
    };
    let (time, seq) = (v.time_ms.to_string(), v.head_seq.to_string());
    let (sig, time, seq) = (Some(v.signature.as_str()), Some(time.as_str()), Some(seq.as_str()));
    assert_eq!(verify(sig, time, seq, None), None, "the echo is optional");
    assert_eq!(verify(None, time, seq, None).as_deref(), Some("no x-engine-signature: the response is unsigned"));
    assert_eq!(verify(sig, None, seq, None).as_deref(), Some("no x-engine-time: the response is unsigned"));
    assert_eq!(verify(sig, time, None, None).as_deref(), Some("no x-engine-seq: the response is unsigned"));
    assert_eq!(verify(sig, Some("soon"), seq, None).as_deref(), Some("x-engine-time is not a decimal number"));
    assert_eq!(verify(sig, time, Some("-1"), None).as_deref(), Some("x-engine-seq is not a decimal number"));
    assert_eq!(
        verify(sig, time, seq, Some(&"00".repeat(32))).as_deref(),
        Some("the response echoes another challenge than the one sent")
    );
}

#[test]
fn every_connection_vector_verifies_to_its_recorded_frame_and_a_garbled_frame_ends_it() {
    let vectors: Vectors = serde_json::from_str(VECTORS).unwrap();
    for v in &vectors.connections {
        let expected = vectors.expected(v.chain_id, &v.vault, &v.challenge);
        let heartbeat = u32::try_from(v.heartbeat_interval_ms).unwrap();
        let mut verifier = FrameVerifier::new(&expected, &v.path_and_query, Some(heartbeat));
        let results: Vec<Result<String, String>> = v
            .frames
            .iter()
            .zip(&v.arrivals)
            .map(|(frame, at)| verifier.verify_frame(&frame.to_string(), *at as f64))
            .collect();
        assert_eq!(results.iter().take_while(|r| r.is_ok()).count(), v.verified, "{}", v.name);
        let point =
            v.point.as_ref().map(|point| verifier.confirm_point(&point.to_string(), v.point_arrival.unwrap() as f64));
        let failed = v.frames.get(v.verified).map(|frame| (v.verified, frame["n"].as_u64().unwrap()));
        let expected_error = v.error.as_deref().map(|kind| frame_message_of(kind, failed, v));
        let error = results.iter().find_map(|r| r.clone().err()).or_else(|| point.and_then(Result::err));
        assert_eq!(error, expected_error, "{}", v.name);
        for (frame, result) in v.frames.iter().zip(&results).take(v.verified) {
            assert_eq!(result.as_deref().ok(), frame["msg"].as_str(), "{}: the message is returned", v.name);
        }
        assert_eq!(verifier.confirmed(), v.confirmed, "{}: confirmed", v.name);
        assert_eq!(verifier.unconfirmed_from(), v.unconfirmed.map(|(first, _)| first), "{}: unconfirmed", v.name);
        assert_eq!(verifier.confirmed_offset(), v.confirmed_offset, "{}: confirmed offset", v.name);
    }

    let v = vectors.connections.iter().find(|v| v.error.is_none()).unwrap();
    let expected = vectors.expected(v.chain_id, &v.vault, &v.challenge);
    let mut verifier = FrameVerifier::new(&expected, &v.path_and_query, None);
    let err = verifier.verify_frame("not json", 0.0).unwrap_err();
    assert!(err.starts_with("not a signed frame: "), "{err}");
    let err = verifier.verify_frame(&v.frames[0].to_string(), 0.0).unwrap_err();
    assert_eq!(err, message_of("connection_failed", None));
}

#[test]
fn a_page_checks_the_deadline_on_its_own_clock_and_a_silent_connection_fails() {
    let vectors: Vectors = serde_json::from_str(VECTORS).unwrap();
    let v = vectors.connections.iter().find(|v| v.name == "an unconfirmed tail").unwrap();
    let expected = vectors.expected(v.chain_id, &v.vault, &v.challenge);
    let mut verifier = FrameVerifier::new(&expected, &v.path_and_query, Some(1_000));
    for (frame, at) in v.frames.iter().zip(&v.arrivals) {
        verifier.verify_frame(&frame.to_string(), *at as f64).unwrap();
    }
    assert_eq!((verifier.confirmed(), verifier.unconfirmed_from()), (Some(0), Some(1)));
    // Frame 1 arrived at 100 ms: no point by 3,100 ms is a failure, found by the page's timer alone.
    assert_eq!(verifier.check(3_100.9), Ok(()));
    assert_eq!(verifier.check(3_101.0), Err("no ML-DSA signature confirmed frame 1 within 3000 ms".into()));
    assert_eq!(verifier.check(3_101.0), Err(message_of("connection_failed", None)));
    for bad in [f64::NAN, f64::INFINITY, -1.0] {
        assert_eq!(verifier.check(bad), Err("nowMs is not a monotonic time".into()), "{bad}");
    }

    // The alpha's identity reads no point and needs none.
    let classical = ExpectedSigner::classical_only(&vectors.signer, v.chain_id, &v.vault, &v.challenge).unwrap();
    let mut verifier = FrameVerifier::new(&classical, &v.path_and_query, None);
    for frame in &v.frames {
        verifier.verify_frame(&frame.to_string(), 0.0).unwrap();
    }
    assert_eq!((verifier.confirmed(), verifier.unconfirmed_from()), (Some(1), None));
    assert_eq!(verifier.check(f64::MAX), Ok(()));
}

#[test]
fn malformed_signer_inputs_are_refused() {
    let challenge = "8f".repeat(32);
    let vault = format!("0x{}", "5f".repeat(20));
    let key = pq_key(0x5e).to_base64();
    assert_eq!(
        ExpectedSigner::new("5e5e", &key, 1, &vault, &challenge).err().as_deref(),
        Some("the signer is not 0x and 40 hex digits")
    );
    assert_eq!(
        ExpectedSigner::new(&vault, &key, 1, "0x5f", &challenge).err().as_deref(),
        Some("the vault is not 0x and 40 hex digits")
    );
    assert_eq!(
        ExpectedSigner::new(&vault, &key[4..], 1, &vault, &challenge).err().as_deref(),
        Some("the ML-DSA public key is not 1952 bytes of standard base64")
    );
    assert!(ExpectedSigner::new(&vault, &key, 1, &vault, &format!("0x{challenge}")).is_err());
    assert!(ExpectedSigner::new(&vault.to_uppercase().replacen("0X", "0x", 1), &key, 1, &vault, &challenge).is_ok());
}

// ── Helpers ──

/// 2027-01-01, inside every fixture's window.
const NOW_MS: f64 = 1_798_761_600_000.0;

#[derive(Deserialize)]
struct Vectors {
    signer: String,
    pq_public_key: String,
    responses: Vec<ResponseVector>,
    connections: Vec<ConnectionVector>,
}

#[derive(Deserialize)]
struct ResponseVector {
    name: String,
    chain_id: u64,
    vault: String,
    challenge: String,
    time_ms: u64,
    head_seq: u64,
    status: u16,
    method: String,
    path_and_query: String,
    request_body: String,
    body: String,
    signature: String,
    pq_signature: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct ConnectionVector {
    name: String,
    chain_id: u64,
    vault: String,
    challenge: String,
    path_and_query: String,
    heartbeat_interval_ms: u64,
    frames: Vec<serde_json::Value>,
    arrivals: Vec<u64>,
    verified: usize,
    error: Option<String>,
    confirmed: Option<u64>,
    unconfirmed: Option<(u64, u64)>,
    confirmed_offset: Option<String>,
    point: Option<serde_json::Value>,
    point_arrival: Option<u64>,
}

impl Vectors {
    /// The vectors' hybrid signer, for a deployment and challenge.
    fn expected(&self, chain_id: u64, vault: &str, challenge: &str) -> ExpectedSigner {
        ExpectedSigner::new(&self.signer, &self.pq_public_key, chain_id, vault, challenge).unwrap()
    }
}

/// The collateral document a node would serve for `chain`.
fn collateral(chain: &TestChain) -> String {
    String::from_utf8(collateral_of(chain, &crl_revoking(chain, &[])).to_json()).unwrap()
}

/// `message_of` for connection `v`'s error kind: an unsupported version names the frame's version, and
/// a missed deadline the oldest unconfirmed frame `v` holds and its budget.
fn frame_message_of(kind: &str, failed: Option<(usize, u64)>, v: &ConnectionVector) -> String {
    match kind {
        "unsupported_version" => format!("frame version {} is not 2", v.frames[failed.unwrap().0]["v"]),
        "pq_deadline" => format!(
            "no ML-DSA signature confirmed frame {} within {} ms",
            v.unconfirmed.unwrap().0,
            v.heartbeat_interval_ms + 2_000
        ),
        _ => message_of(kind, failed),
    }
}

/// The message `engine_wire` gives for a vector's error kind; an out-of-sequence frame names the
/// place that was due and the `n` that came.
fn message_of(kind: &str, failed: Option<(usize, u64)>) -> String {
    match (kind, failed) {
        ("malformed_signature", _) => "the signature is not 0x and 65 bytes of hex ending in v 27 or 28".into(),
        ("wrong_signer", _) => "the signature is not the attested key's over these bytes".into(),
        ("missing_pq_signature", _) => "no ML-DSA signature, which the attested identity requires".into(),
        ("malformed_pq_signature", _) => "the ML-DSA signature is not 3309 bytes of standard base64".into(),
        ("wrong_pq_signer", _) => "the ML-DSA signature is not the attested key's over these bytes".into(),
        ("out_of_sequence", Some((due, got))) => format!("frame {got} arrived where frame {due} was due"),
        ("connection_failed", _) => "an earlier frame on this connection failed".into(),
        (other, _) => panic!("no message for {other}"),
    }
}
