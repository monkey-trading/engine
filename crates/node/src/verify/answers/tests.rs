//! Saved headers in curl's layout, each alteration a check refuses, and a frame removed from a
//! capture, its chain points stripped past their deadline or forged.

use super::*;
use engine_wire::{FRAME_VERSION, Response, SignedFrame};

use crate::tee::{EnclaveKey, MockAttestor, attest_bundle};
use crate::test_support::{dev_config, scratch_dir, signing};

const CHALLENGE: [u8; 32] = [0x8f; 32];
const ORDER: &[u8] = br#"{"account":"0x0707070707070707070707070707070707070707","nonce":5}"#;
const BODY: &[u8] = br#"{"error":"invalid nonce","expected":7}"#;
const STREAM: &str = "/v1/stream?after=12:0&signed=1&challenge=8f";

#[test]
fn a_saved_response_verifies_with_header_names_in_any_case_after_an_informational_one() {
    let headers = format!("HTTP/1.1 100 Continue\r\n\r\n{}", saved_headers("HTTP/1.1 409 Conflict", 409, BODY));
    let headers = headers.replace("x-engine-", "X-ENGINE-");
    let verified = verify_saved_response(&expected(), &order(ORDER), &headers, BODY).unwrap();
    assert_eq!(verified, VerifiedResponse { status: 409, time_ms: 1_793_145_600_000, head_seq: 77 });
    // An HTTP/2 status line carries no reason phrase.
    let http2 = saved_headers("HTTP/2 409", 409, BODY);
    assert!(verify_saved_response(&expected(), &order(ORDER), &http2, BODY).is_ok());
}

#[test]
fn a_saved_response_fails_when_anything_it_was_signed_over_differs() {
    let headers = saved_headers("HTTP/1.1 409 Conflict", 409, BODY);
    let other_challenge = Expected { challenge: [0x90; 32], ..expected() };
    let unechoed: String =
        headers.lines().filter(|l| !l.starts_with(CHALLENGE_HEADER)).map(|l| format!("{l}\n")).collect();
    let refused = "not the attested key";
    let other_order = br#"{"account":"0x0808080808080808080808080808080808080808","nonce":5}"#;
    let get = SentRequest { method: "GET", ..order(ORDER) };
    let path = SentRequest { path_and_query: "/v1/orders/cancel", ..order(ORDER) };
    for (what, expected, request, headers, body, error) in [
        ("body", expected(), order(ORDER), headers.clone(), &br#"{"error":"x","expected":7}"#[..], refused),
        ("request body", expected(), order(other_order), headers.clone(), BODY, refused),
        ("status", expected(), order(ORDER), headers.replace("409 Conflict", "200 OK"), BODY, refused),
        ("path", expected(), path, headers.clone(), BODY, refused),
        ("method", expected(), get, headers.clone(), BODY, refused),
        ("echoed challenge", other_challenge, order(ORDER), headers.clone(), BODY, "echoes another challenge"),
        ("challenge", Expected { challenge: [0x90; 32], ..expected() }, order(ORDER), unechoed, BODY, refused),
        (
            "signer",
            Expected { signer: Signer::hybrid([0x11; 20], test_pq_key()), ..expected() },
            order(ORDER),
            headers.clone(),
            BODY,
            refused,
        ),
        (
            "ML-DSA key",
            Expected { signer: Signer::hybrid(EnclaveKey::test_key().address(), other_pq_key()), ..expected() },
            order(ORDER),
            headers.clone(),
            BODY,
            refused,
        ),
        ("chain id", Expected { chain_id: 1, ..expected() }, order(ORDER), headers.clone(), BODY, refused),
        ("time", expected(), order(ORDER), headers.replace("1793145600000", "1793145600001"), BODY, refused),
    ] {
        let err = verify_saved_response(&expected, &request, &headers, body).unwrap_err();
        assert!(format!("{err:#}").contains(error), "{what}: {err:#}");
    }
}

#[test]
fn a_response_without_its_signature_headers_or_with_one_twice_is_refused() {
    let headers = saved_headers("HTTP/1.1 409 Conflict", 409, BODY);
    let without =
        |name: &str| headers.lines().filter(|l| !l.starts_with(name)).map(|l| format!("{l}\n")).collect::<String>();
    for name in [SIGNATURE_HEADER, TIME_HEADER, SEQ_HEADER] {
        let err = verify_saved_response(&expected(), &order(ORDER), &without(name), BODY).unwrap_err();
        assert!(format!("{err:#}").contains("unsigned"), "{name}: {err:#}");
    }
    let err = verify_saved_response(&expected(), &order(ORDER), &without(PQ_SIGNATURE_HEADER), BODY).unwrap_err();
    assert_eq!(format!("{err:#}"), "no ML-DSA signature, which the attested identity requires");
    // Only the named legacy path reads a response without its ML-DSA half.
    let classical = Expected { signer: Signer::classical_only(EnclaveKey::test_key().address()), ..expected() };
    assert!(verify_saved_response(&classical, &order(ORDER), &without(PQ_SIGNATURE_HEADER), BODY).is_ok());
    let twice = headers.replacen(TIME_HEADER, &format!("{TIME_HEADER}: 1\r\n{TIME_HEADER}"), 1);
    let err = verify_saved_response(&expected(), &order(ORDER), &twice, BODY).unwrap_err();
    assert!(format!("{err:#}").contains("appears twice"), "{err:#}");
    let err = verify_saved_response(&expected(), &order(ORDER), "x-engine-seq: 1\n", BODY).unwrap_err();
    assert!(format!("{err:#}").contains("no status line"), "{err:#}");
}

#[test]
fn a_saved_connection_verifies_and_a_removed_garbled_or_misattributed_frame_fails_at_its_line() {
    let frames = saved_frames(4, |n| n == 0 || n == 3).join("\n");
    let verify =
        |expected: &Expected, stream: &str, text: &str| verify_saved_frames(expected, stream, text, None, 1_000);
    let confirmed = VerifiedFrames { count: 4, confirmed: Some(3), unconfirmed: None };
    assert_eq!(verify(&expected(), STREAM, &frames).unwrap(), confirmed);

    let mut gap: Vec<&str> = frames.lines().collect();
    gap.remove(2);
    let err = verify(&expected(), STREAM, &gap.join("\n")).unwrap_err();
    assert_eq!(format!("{err:#}"), "line 3: frame 3 arrived where frame 2 was due");

    let garbled = frames.replacen(r#""n":1"#, r#""n":"one""#, 1);
    let err = verify(&expected(), STREAM, &garbled).unwrap_err();
    assert!(format!("{err:#}").starts_with("line 2: not a signed frame"), "{err:#}");

    let refused = "line 1: the signature is not the attested key's over these bytes";
    let other = Expected { challenge: [0x90; 32], ..expected() };
    assert_eq!(format!("{:#}", verify(&other, STREAM, &frames).unwrap_err()), refused);
    let rewritten = STREAM.replace("after=12:0", "after=40:0");
    assert_eq!(format!("{:#}", verify(&expected(), &rewritten, &frames).unwrap_err()), refused);

    assert_eq!(format!("{:#}", verify(&expected(), STREAM, "\n").unwrap_err()), "no frames");
}

#[test]
fn a_saved_connection_needs_its_points_in_time_and_reports_the_frames_after_its_last() {
    let unpointed = saved_frames(4, |n| n == 0).join("\n");
    let verify = |text: &str, arrivals: Option<&[u64]>| verify_saved_frames(&expected(), STREAM, text, arrivals, 1_000);
    // A connection that ends after its last point leaves the frames since unconfirmed.
    let tail = VerifiedFrames { count: 4, confirmed: Some(0), unconfirmed: Some((1, 3)) };
    assert_eq!(verify(&unpointed, Some(&[0, 100, 200, 3_100])).unwrap(), tail);
    let (signer, key) = (EnclaveKey::test_key().address_hex(), hex::encode(test_pq_key().key_id()));
    assert_eq!(
        tail.summary(&expected()),
        format!(
            "verified: 4 frames, n 0 to 3, signed by {signer} and ML-DSA key 0x{key}; confirmed through n 0, n 1 to 3 unconfirmed"
        )
    );
    // Frame 1 waits more than the heartbeat interval and 2 s for a point.
    let err = verify(&unpointed, Some(&[0, 100, 200, 3_101])).unwrap_err();
    assert_eq!(format!("{err:#}"), "line 4: no ML-DSA signature confirmed frame 1 within 3000 ms");
    let err = verify(&unpointed, Some(&[0, 100])).unwrap_err();
    assert_eq!(format!("{err:#}"), "2 arrivals for 4 lines of frames and bare points");
    // A bare point after them, as the server's trusted time halts, confirms them in time.
    let pq = EnclaveKey::test_key().sign_pq(last_digest(&unpointed)).unwrap();
    let point = serde_json::json!({ "type": "point", "n": 3, "pq": pq });
    let halted = format!("{unpointed}\n{point}");
    let confirmed = VerifiedFrames { count: 4, confirmed: Some(3), unconfirmed: None };
    assert_eq!(verify(&halted, Some(&[0, 100, 200, 3_100, 3_100])).unwrap(), confirmed);

    // A point by another key fails at once.
    let mut forged: Vec<SignedFrame> =
        saved_frames(4, |n| n == 0 || n == 3).iter().map(|line| serde_json::from_str(line).unwrap()).collect();
    forged[3].pq = forged[0].pq.clone();
    let forged: Vec<String> = forged.iter().map(|frame| serde_json::to_string(frame).unwrap()).collect();
    let err = verify(&forged.join("\n"), None).unwrap_err();
    assert_eq!(format!("{err:#}"), "line 4: the ML-DSA signature is not the attested key's over these bytes");

    // The alpha's frames, version 1 with no points, verify only for a caller that names the alpha.
    let alpha: Vec<String> = unpointed
        .lines()
        .map(|line| SignedFrame { v: 1, pq: None, ..serde_json::from_str(line).unwrap() })
        .map(|frame| serde_json::to_string(&frame).unwrap())
        .collect();
    let alpha = alpha.join("\n");
    let err = verify(&alpha, None).unwrap_err();
    assert_eq!(format!("{err:#}"), "line 1: frame version 1 is not 2");
    let classical = Expected { signer: Signer::classical_only(EnclaveKey::test_key().address()), ..expected() };
    let all = VerifiedFrames { count: 4, confirmed: Some(3), unconfirmed: None };
    assert_eq!(verify_saved_frames(&classical, STREAM, &alpha, None, 1_000).unwrap(), all);
    let none = VerifiedFrames { count: 2, confirmed: None, unconfirmed: Some((0, 1)) };
    assert_eq!(
        none.summary(&classical),
        format!(
            "verified: 2 frames, n 0 to 1, signed by {signer} and ECDSA alone; none confirmed, n 0 to 1 unconfirmed"
        )
    );
}

#[test]
fn arrivals_are_one_decimal_number_a_line() {
    assert_eq!(arrivals("0\n\n 1500 \n3101\n").unwrap(), [0, 1_500, 3_101]);
    let err = arrivals("0\n1.5\n").unwrap_err();
    assert!(format!("{err:#}").starts_with("arrival line 2"), "{err:#}");
}

#[test]
fn the_ml_dsa_key_comes_from_a_key_file_an_attestation_or_the_named_legacy_path() {
    let dir = scratch_dir("verify-pq-key");
    std::fs::create_dir_all(&dir).unwrap();
    let key = EnclaveKey::test_key();
    let address = AccountId(key.address());
    let args = |pq_key: Option<&str>, attestation: Option<&str>, classical_only| PqKeyArgs {
        pq_key: pq_key.map(|name| dir.join(name)),
        attestation: attestation.map(|name| dir.join(name)),
        classical_only,
    };
    std::fs::write(dir.join("key"), format!("{}\n", key.pq_public_key().to_base64())).unwrap();
    let hybrid = Signer::hybrid(key.address(), key.pq_public_key().clone());
    assert_eq!(args(Some("key"), None, false).signer(address).unwrap(), hybrid);
    let attested = attest_bundle(&MockAttestor, &key.attestation_bundle([1; 32], [2; 32])).unwrap();
    std::fs::write(dir.join("v2.json"), serde_json::to_vec(&attested).unwrap()).unwrap();
    assert_eq!(args(None, Some("v2.json"), false).signer(address).unwrap(), hybrid);
    assert_eq!(args(None, None, true).signer(address).unwrap(), Signer::classical_only(key.address()));

    let classical = AttestationBundle { pq_public_key: None, ..key.attestation_bundle([1; 32], [2; 32]) };
    let v1 = attest_bundle(&MockAttestor, &classical).unwrap();
    std::fs::write(dir.join("v1.json"), serde_json::to_vec(&v1).unwrap()).unwrap();
    let swapped = engine_verify::Attestation { pq_public_key: Some(other_pq_key().to_base64()), ..attested };
    std::fs::write(dir.join("swapped.json"), serde_json::to_vec(&swapped).unwrap()).unwrap();
    std::fs::write(dir.join("not-a-key"), "0x00").unwrap();
    for (what, args, address, refusal) in [
        ("a v1 bundle", args(None, Some("v1.json"), false), address, "only the alpha deployment's answers"),
        ("another enclave", args(None, Some("v2.json"), false), AccountId([0x11; 20]), "not --signer"),
        ("a swapped key", args(None, Some("swapped.json"), false), address, "not the one the bundle binds"),
        ("a malformed key file", args(Some("not-a-key"), None, false), address, "is not an ML-DSA-65 key"),
        ("no key named", args(None, None, false), address, "exactly one"),
    ] {
        let err = args.signer(address).unwrap_err();
        assert!(format!("{err:#}").contains(refusal), "{what}: {err:#}");
    }
}

#[test]
fn a_challenge_argument_is_64_hex_characters() {
    assert_eq!(parse_challenge_arg(&"8f".repeat(32)), Ok(CHALLENGE));
    assert!(parse_challenge_arg(&format!("0x{}", "8f".repeat(32))).is_err());
}

// ── Helpers ──

/// The dev node's signer and deployment, under `CHALLENGE`.
fn expected() -> Expected {
    let cfg = dev_config();
    Expected {
        signer: Signer::hybrid(EnclaveKey::test_key().address(), test_pq_key()),
        chain_id: cfg.custody.chain_id,
        vault: cfg.custody.vault.parse().unwrap(),
        challenge: CHALLENGE,
    }
}

/// `POST /v1/orders` of `body`.
fn order(body: &[u8]) -> SentRequest<'_> {
    SentRequest { method: "POST", path_and_query: "/v1/orders", body }
}

/// The headers the dev node sends with `body` in answer to `order(ORDER)`, as `curl -D` saves them.
fn saved_headers(status_line: &str, status: u16, body: &[u8]) -> String {
    let (time_ms, head_seq) = (1_793_145_600_000, 77);
    let response = Response {
        challenge: CHALLENGE,
        time_ms,
        head_seq,
        status,
        method: "POST",
        path_and_query: "/v1/orders",
        request_body: ORDER,
        body,
    };
    let signature = signing().sign_response(&response).unwrap();
    format!(
        "{status_line}\r\ncontent-type: application/json\r\n{SIGNATURE_HEADER}: {}\r\n{PQ_SIGNATURE_HEADER}: {}\r\n\
         {TIME_HEADER}: {time_ms}\r\n{SEQ_HEADER}: {head_seq}\r\n{CHALLENGE_HEADER}: {}\r\n\r\n",
        signature.ecdsa,
        signature.pq,
        hex::encode(CHALLENGE)
    )
}

/// The test key's ML-DSA-65 public key, which the dev node's answers are signed under.
fn test_pq_key() -> PqPublicKey {
    EnclaveKey::test_key().pq_public_key().clone()
}

/// An ML-DSA-65 key the dev node does not hold.
fn other_pq_key() -> PqPublicKey {
    EnclaveKey::generate().pq_public_key().clone()
}

/// The dev node's first `count` frames on the connection `GET` of `STREAM` opened with `CHALLENGE`,
/// one JSON a line, each frame `point` names a chain point.
fn saved_frames(count: u64, point: impl Fn(u64) -> bool) -> Vec<String> {
    let (connection, mut previous) = (Connection::new(CHALLENGE, STREAM), [0; 32]);
    (0..count)
        .map(|n| {
            let (time, msg) = (1_793_145_600_000 + n, format!(r#"{{"type":"heartbeat","head":"{n}:0"}}"#));
            let signed = signing().sign_frame(&connection, &previous, (n, time), &msg, point(n)).unwrap();
            previous = signed.digest;
            let frame = SignedFrame { v: FRAME_VERSION, n, time, msg, sig: signed.sig, pq: signed.pq };
            serde_json::to_string(&frame).unwrap()
        })
        .collect()
}

/// The digest of the last of `text`'s frames, one a line, on the connection `STREAM` opened.
fn last_digest(text: &str) -> [u8; 32] {
    let connection = Connection::new(CHALLENGE, STREAM);
    text.lines().map(|line| serde_json::from_str::<SignedFrame>(line).unwrap()).fold([0; 32], |previous, frame| {
        engine_wire::frame_digest(&expected().deployment(), &connection, &previous, frame.n, frame.time, &frame.msg)
    })
}
