use super::*;
use crate::test_keys::TestKey;

const DEPLOYMENT: Deployment = Deployment { chain_id: 31337, vault: [0x5f; 20] };
const CHALLENGE: [u8; 32] = [0xc4; 32];
const STREAM: &str = "/v1/stream?after=1200:3&signed=1&challenge=c4";

#[test]
fn a_response_verifies_only_under_every_field_it_was_signed_over() {
    let key = key(0x43);
    let base = response(br#"[{"id":1}]"#);
    let (signature, pq) = sign_both(&key, response_digest(&DEPLOYMENT, &base));
    assert_eq!(verify_response(&key.signer(), &DEPLOYMENT, &base, &signature, Some(&pq)), Ok(()));

    let other_chain = Deployment { chain_id: 1, ..DEPLOYMENT };
    let other_vault = Deployment { vault: [0x60; 20], ..DEPLOYMENT };
    let changed: [(&str, Deployment, Response<'_>); 11] = [
        ("body", DEPLOYMENT, Response { body: br#"[{"id":2}]"#, ..base }),
        ("request body", DEPLOYMENT, Response { request_body: br#"{"nonce":8}"#, ..base }),
        ("status", DEPLOYMENT, Response { status: 500, ..base }),
        ("path", DEPLOYMENT, Response { path_and_query: "/v1/house", ..base }),
        ("method", DEPLOYMENT, Response { method: "GET", ..base }),
        // The zero byte keeps the method and path from trading characters.
        ("method and path boundary", DEPLOYMENT, Response { method: "POST/v1", path_and_query: "/orders", ..base }),
        ("challenge", DEPLOYMENT, Response { challenge: [0xc5; 32], ..base }),
        ("time", DEPLOYMENT, Response { time_ms: base.time_ms + 1, ..base }),
        ("head seq", DEPLOYMENT, Response { head_seq: base.head_seq + 1, ..base }),
        ("chain id", other_chain, base),
        ("vault", other_vault, base),
    ];
    for (what, deployment, response) in changed {
        assert_eq!(
            verify_response(&key.signer(), &deployment, &response, &signature, Some(&pq)),
            Err(Error::WrongSigner),
            "a changed {what} still verified"
        );
        // The ML-DSA half binds the field on its own: with the ECDSA half signed again over the
        // changed response, the original ML-DSA half is refused.
        let resigned = sign(&key, response_digest(&deployment, &response));
        assert_eq!(
            verify_response(&key.signer(), &deployment, &response, &resigned, Some(&pq)),
            Err(Error::WrongPqSigner),
            "a changed {what} kept the ML-DSA half"
        );
    }
}

#[test]
fn a_response_signed_by_another_key_fails() {
    let response = response(b"[]");
    let (signature, pq) = sign_both(&key(0x44), response_digest(&DEPLOYMENT, &response));
    assert_eq!(
        verify_response(&key(0x43).signer(), &DEPLOYMENT, &response, &signature, Some(&pq)),
        Err(Error::WrongSigner)
    );
}

#[test]
fn a_malformed_signature_is_refused() {
    let response = response(b"[]");
    let (good, pq) = sign_both(&key(0x43), response_digest(&DEPLOYMENT, &response));
    let with_v = |v: &str| format!("{}{v}", &good[..good.len() - 2]);
    for bad in [
        good.trim_start_matches("0x").to_owned(),
        good[..good.len() - 2].to_owned(),
        format!("{good}00"),
        good.replacen('a', "g", 1).replacen('b', "g", 1),
        with_v("1d"),
        with_v("00"),
        format!("0x{}1b", "00".repeat(64)),
    ] {
        assert_eq!(
            verify_response(&key(0x43).signer(), &DEPLOYMENT, &response, &bad, Some(&pq)),
            Err(Error::MalformedSignature),
            "{bad}"
        );
    }
}

#[test]
fn a_received_response_needs_the_ml_dsa_header_its_signer_names() {
    let key = key(0x43);
    let request = SentRequest { method: "POST", path_and_query: "/v1/orders", body: br#"{"nonce":7}"# };
    let body = b"[]";
    let (signature, pq) = sign_both(&key, response_digest(&DEPLOYMENT, &response(body)));
    let (time, seq) = ("1792540800000".to_owned(), "42".to_owned());
    let received = |pq_signature| Received {
        status: 409,
        signature: Some(&signature),
        pq_signature,
        time: Some(&time),
        seq: Some(&seq),
        challenge: None,
        body,
    };
    let verified = VerifiedResponse { status: 409, time_ms: 1_792_540_800_000, head_seq: 42 };
    let check = |signer: &Signer, pq_signature| {
        verify_received(signer, &DEPLOYMENT, &CHALLENGE, &request, &received(pq_signature))
    };
    assert_eq!(check(&key.signer(), Some(&pq)), Ok(verified));
    assert_eq!(check(&key.signer(), None), Err(ReceivedError::Signature(Error::MissingPqSignature)));
    // Only a caller that names the legacy path reads the ECDSA half alone.
    let classical = Signer::classical_only(key.address());
    assert_eq!(check(&classical, None), Ok(VerifiedResponse { status: 409, time_ms: 1_792_540_800_000, head_seq: 42 }));
}

#[test]
fn a_challenge_is_exactly_64_hex_characters() {
    assert_eq!(parse_challenge(&"c4".repeat(32)), Some(CHALLENGE));
    assert_eq!(parse_challenge(&"C4".repeat(32)), Some(CHALLENGE));
    assert_eq!(parse_challenge(&"0".repeat(64)), Some([0; 32]));
    for bad in [
        "c4".repeat(31) + "c",
        "c4".repeat(32) + "c",
        format!("0x{}", "c4".repeat(31)),
        format!("+f{}", "c4".repeat(31)),
        "g4".repeat(32),
        String::new(),
    ] {
        assert_eq!(parse_challenge(&bad), None, "{bad}");
    }
}

#[test]
fn frames_verify_from_zero_in_order() {
    let key = key(0x43);
    let mut verifier = FrameVerifier::new(signer(&key), DEPLOYMENT, connection());
    for frame in frames(&key, DEPLOYMENT, connection(), 3, 0) {
        assert_eq!(verifier.verify(&frame), Ok(()));
    }
}

#[test]
fn a_dropped_repeated_or_reordered_frame_fails_where_it_breaks_the_sequence() {
    let key = key(0x43);
    let sent = frames(&key, DEPLOYMENT, connection(), 3, 0);
    for (what, order, fails_at, error) in [
        ("dropped", vec![0, 2], 1, Error::OutOfSequence { expected: 1, got: 2 }),
        ("repeated", vec![0, 1, 1], 2, Error::OutOfSequence { expected: 2, got: 1 }),
        ("reordered", vec![1, 0], 0, Error::OutOfSequence { expected: 0, got: 1 }),
    ] {
        let mut verifier = FrameVerifier::new(signer(&key), DEPLOYMENT, connection());
        for (at, index) in order.into_iter().enumerate() {
            let result = verifier.verify(&sent[index]);
            if at < fails_at {
                assert_eq!(result, Ok(()), "{what}: frame {at}");
            } else {
                assert_eq!(result, Err(error), "{what}: frame {at}");
                break;
            }
        }
    }
}

#[test]
fn a_frame_from_another_connection_request_deployment_or_key_fails() {
    let key = key(0x43);
    let after_another = Connection::new(CHALLENGE, "/v1/stream?after=1500:0&signed=1&challenge=c4");
    for (what, frame) in [
        ("challenge", frames(&key, DEPLOYMENT, Connection { challenge: [0xc5; 32], ..connection() }, 1, 0)),
        ("opening request", frames(&key, DEPLOYMENT, after_another, 1, 0)),
        ("chain id", frames(&key, Deployment { chain_id: 1, ..DEPLOYMENT }, connection(), 1, 0)),
        ("vault", frames(&key, Deployment { vault: [0x60; 20], ..DEPLOYMENT }, connection(), 1, 0)),
        ("key", frames(&self::key(0x44), DEPLOYMENT, connection(), 1, 0)),
    ] {
        let mut verifier = FrameVerifier::new(signer(&key), DEPLOYMENT, connection());
        assert_eq!(verifier.verify(&frame[0]), Err(Error::WrongSigner), "a frame for another {what} verified");
    }
}

#[test]
fn a_frame_spliced_in_from_a_second_connection_with_the_same_challenge_and_request_fails() {
    let key = key(0x43);
    // Two connections the node opened for the same request, whose frames differ only in time.
    let (first, second) = (frames(&key, DEPLOYMENT, connection(), 3, 0), frames(&key, DEPLOYMENT, connection(), 3, 7));
    let mut verifier = FrameVerifier::new(signer(&key), DEPLOYMENT, connection());
    assert_eq!(verifier.verify(&first[0]), Ok(()));
    assert_eq!(verifier.verify(&second[1]), Err(Error::WrongSigner));
    // The second connection still verifies on its own.
    let mut verifier = FrameVerifier::new(signer(&key), DEPLOYMENT, connection());
    assert!(second.iter().all(|frame| verifier.verify(frame).is_ok()));
}

#[test]
fn a_frame_with_an_altered_message_time_or_version_fails() {
    let key = key(0x43);
    let frame = frames(&key, DEPLOYMENT, connection(), 1, 0).remove(0);
    for (what, altered, error) in [
        ("message", SignedFrame { msg: frame.msg.replace("0:0", "0:1"), ..frame.clone() }, Error::WrongSigner),
        ("time", SignedFrame { time: frame.time + 1, ..frame.clone() }, Error::WrongSigner),
        ("version", SignedFrame { v: 2, ..frame.clone() }, Error::UnsupportedVersion(2)),
    ] {
        let mut verifier = FrameVerifier::new(signer(&key), DEPLOYMENT, connection());
        assert_eq!(verifier.verify(&altered), Err(error), "an altered {what}");
    }
}

#[test]
fn once_a_frame_fails_no_later_frame_verifies() {
    let key = key(0x43);
    let sent = frames(&key, DEPLOYMENT, connection(), 2, 0);
    let mut verifier = FrameVerifier::new(signer(&key), DEPLOYMENT, connection());
    let forged = SignedFrame { msg: "{}".into(), ..sent[0].clone() };
    assert_eq!(verifier.verify(&forged), Err(Error::WrongSigner));
    // The genuine frame 0, and then frame 1, would otherwise verify.
    assert_eq!(verifier.verify(&sent[0]), Err(Error::ConnectionFailed));
    assert_eq!(verifier.verify(&sent[1]), Err(Error::ConnectionFailed));
}

#[test]
fn the_two_tags_are_distinct_and_neither_prefixes_the_other() {
    assert!(!RESPONSE_TAG.starts_with(FRAME_TAG) && !FRAME_TAG.starts_with(RESPONSE_TAG));
}

// ── Helpers ──

fn key(byte: u8) -> TestKey {
    TestKey::new(byte)
}

/// The address a frame verifier expects for `key`.
fn signer(key: &TestKey) -> [u8; 20] {
    key.address()
}

/// `key`'s recoverable ECDSA signature over `digest`, as the node writes it.
fn sign(key: &TestKey, digest: [u8; 32]) -> String {
    key.sign_ecdsa(digest)
}

/// `key`'s ECDSA and ML-DSA signatures over `digest`.
fn sign_both(key: &TestKey, digest: [u8; 32]) -> (String, String) {
    (key.sign_ecdsa(digest), key.sign_pq(digest))
}

/// A POST answer: a nonce conflict for an order body.
fn response(body: &[u8]) -> Response<'_> {
    Response {
        challenge: CHALLENGE,
        time_ms: 1_792_540_800_000,
        head_seq: 42,
        status: 409,
        method: "POST",
        path_and_query: "/v1/orders",
        request_body: br#"{"nonce":7}"#,
        body,
    }
}

/// The connection the tests open with `CHALLENGE`.
fn connection() -> Connection {
    Connection::new(CHALLENGE, STREAM)
}

/// The first `count` frames of `connection` that `key` signs for `deployment`, `shift` milliseconds
/// later than a connection with no shift.
fn frames(key: &TestKey, deployment: Deployment, connection: Connection, count: u64, shift: u64) -> Vec<SignedFrame> {
    let mut previous = [0; 32];
    (0..count)
        .map(|n| {
            let (time, msg) = (1_792_540_800_000 + shift + n, format!(r#"{{"offset":"{n}:0","type":"command"}}"#));
            let digest = frame_digest(&deployment, &connection, &previous, n, time, &msg);
            previous = digest;
            SignedFrame { v: FRAME_VERSION, n, time, msg, sig: sign(key, digest) }
        })
        .collect()
}
