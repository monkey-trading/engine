use super::*;
use crate::test_keys::TestKey;
use crate::{
    FRAME_TAG, FRAME_VERSION, FRAME_VERSION_V2, FrameVerifier, PQ_SIGNATURE_HEADER, RESPONSE_TAG, SignedFrame,
    frame_digest, response_digest,
};

const DEPLOYMENT: Deployment = Deployment { chain_id: 31337, vault: [0x5f; 20] };
const CHALLENGE: [u8; 32] = [0xc4; 32];
const HEAD: Head = Head { epoch: 3, turn: 20_765, position: 2, seq: 1_200, prefix: [0xab; 32] };

#[test]
fn a_v2_digest_packs_every_field_at_its_width_in_order() {
    let response = response(b"{}");
    let mut packed = RESPONSE_TAG_V2.to_vec();
    packed.extend(31337u64.to_be_bytes());
    packed.extend([0x5f; 20]);
    packed.extend(3u64.to_be_bytes());
    packed.extend(20_765u64.to_be_bytes());
    packed.extend(2u16.to_be_bytes());
    packed.extend(1_200u64.to_be_bytes());
    packed.extend([0xab; 32]);
    packed.extend(response_inner(&response));
    assert_eq!(response_digest_v2(&DEPLOYMENT, &HEAD, &response), keccak(&packed));

    let mut inner = CHALLENGE.to_vec();
    inner.extend(1_792_540_800_000u64.to_be_bytes());
    inner.extend(1_205u64.to_be_bytes());
    inner.extend(200u16.to_be_bytes());
    inner.extend(request_hash("GET", "/v1/accounts/0x01"));
    inner.extend(Sha256::digest(b""));
    inner.extend(Sha256::digest(b"{}"));
    assert_eq!(response_inner(&response), keccak(&inner));

    let connection = Connection::new(CHALLENGE, "/v1/stream?signed=1&version=2");
    let msg_sha: [u8; 32] = Sha256::digest(b"{}").into();
    let mut inner = CHALLENGE.to_vec();
    inner.extend(connection.request);
    inner.extend([0x0f; 32]);
    inner.extend(4u64.to_be_bytes());
    inner.extend(1_792_540_800_004u64.to_be_bytes());
    inner.extend(msg_sha);
    let inner = keccak(&inner);
    assert_eq!(frame_inner(&connection, &[0x0f; 32], 4, 1_792_540_800_004, &msg_sha), inner);
    let mut packed = FRAME_TAG_V2.to_vec();
    packed.extend(&keccak_preimage_after_tag(&HEAD));
    packed.extend(inner);
    let digest = frame_digest_v2(&DEPLOYMENT, &HEAD, &connection, &[0x0f; 32], 4, 1_792_540_800_004, "{}");
    assert_eq!(digest, keccak(&packed));
}

#[test]
fn a_digest_from_its_inner_hash_is_the_answers_and_the_frames() {
    let response = response(b"{}");
    let inner = response_inner(&response);
    let digest = digest_of_inner(RESPONSE_TAG_V2, &DEPLOYMENT, &HEAD, &inner);
    assert_eq!(digest, response_digest_v2(&DEPLOYMENT, &HEAD, &response));
    let key = TestKey::new(0x43);
    let connection = Connection::new(CHALLENGE, "/v1/stream?signed=1&version=2");
    let sent = v2_frames(&key, connection, &[HEAD, HEAD]);
    let mut verifier = FrameVerifier::new_v2(key.signer(), DEPLOYMENT, connection, 1_000);
    assert_eq!(verifier.inner(), None, "none before the first frame");
    // Each frame chains to the digest its predecessor's inner hash gives.
    let mut previous = [0; 32];
    for frame in &sent {
        verifier.verify(frame, 0).unwrap();
        let sha256 = Sha256::digest(frame.msg.as_bytes()).into();
        let inner = frame_inner(&connection, &previous, frame.n, frame.time, &sha256);
        assert_eq!(verifier.inner(), Some(inner), "frame {}: the inner hash a fault proof takes", frame.n);
        previous = digest_of_inner(FRAME_TAG_V2, &DEPLOYMENT, &HEAD, &inner);
    }
}

#[test]
fn a_v2_answer_verifies_only_under_every_field_of_its_head() {
    let key = TestKey::new(0x43);
    let response = response(br#"{"cash":"1"}"#);
    let digest = response_digest_v2(&DEPLOYMENT, &HEAD, &response);
    let (signature, pq) = (key.sign_ecdsa(digest), key.sign_pq(digest));
    let verify = |head: &Head, response: &Response<'_>, signature: &str, pq: &str| {
        verify_response_v2(&key.signer(), &DEPLOYMENT, head, response, signature, Some(pq))
    };
    assert_eq!(verify(&HEAD, &response, &signature, &pq), Ok(()));
    for (what, head) in [
        ("epoch", Head { epoch: 4, ..HEAD }),
        ("turn", Head { turn: 20_766, ..HEAD }),
        ("position", Head { position: 3, ..HEAD }),
        ("seq", Head { seq: 1_201, ..HEAD }),
        ("prefix", Head { prefix: [0xac; 32], ..HEAD }),
    ] {
        assert_eq!(verify(&head, &response, &signature, &pq), Err(Error::WrongSigner), "another {what}");
        // The ML-DSA half binds the head on its own.
        let resigned = key.sign_ecdsa(response_digest_v2(&DEPLOYMENT, &head, &response));
        assert_eq!(verify(&head, &response, &resigned, &pq), Err(Error::WrongPqSigner), "another {what}'s half");
    }
    let stored = Response { head_seq: response.head_seq + 1, ..response };
    assert_eq!(verify(&HEAD, &stored, &signature, &pq), Err(Error::WrongSigner), "another stored seq");
}

#[test]
fn a_v1_signature_never_verifies_as_v2_nor_a_v2_one_as_v1() {
    let key = TestKey::new(0x43);
    let response = response(b"[]");
    let v1 = response_digest(&DEPLOYMENT, &response);
    let v2 = response_digest_v2(&DEPLOYMENT, &HEAD, &response);
    assert_ne!(v1, v2);
    let signer = key.signer();
    let as_v2 = verify_response_v2(&signer, &DEPLOYMENT, &HEAD, &response, &key.sign_ecdsa(v1), Some(&key.sign_pq(v1)));
    assert_eq!(as_v2, Err(Error::WrongSigner));
    let as_v1 = crate::verify_response(&signer, &DEPLOYMENT, &response, &key.sign_ecdsa(v2), Some(&key.sign_pq(v2)));
    assert_eq!(as_v1, Err(Error::WrongSigner));
}

#[test]
fn no_signed_tag_is_a_prefix_of_another() {
    let tags: [&[u8]; 4] = [RESPONSE_TAG, FRAME_TAG, RESPONSE_TAG_V2, FRAME_TAG_V2];
    for (i, a) in tags.iter().enumerate() {
        for b in &tags[i + 1..] {
            assert!(!a.starts_with(b) && !b.starts_with(a));
        }
    }
}

#[test]
fn a_received_v2_answer_needs_every_v2_header() {
    let key = TestKey::new(0x43);
    let request = SentRequest { method: "GET", path_and_query: "/v1/accounts/0x01", body: b"" };
    let response = response(b"{}");
    let digest = response_digest_v2(&DEPLOYMENT, &HEAD, &response);
    let (signature, pq) = (key.sign_ecdsa(digest), key.sign_pq(digest));
    let (prefix, challenge) = (prefix_hex(&HEAD.prefix), "c4".repeat(32));
    let fields = [
        ("1792540800000", TIME_HEADER),
        ("1205", SEQ_HEADER),
        ("3", EPOCH_HEADER),
        ("20765", TURN_HEADER),
        ("2", POSITION_HEADER),
        ("1200", HISTORY_SEQ_HEADER),
        (prefix.as_str(), PREFIX_HEADER),
        (signature.as_str(), SIGNATURE_HEADER),
    ];
    let other_prefix = prefix_hex(&[0xac; 32]);
    let received = |skip, replace| headers(&fields, (&pq, &challenge), skip, replace);
    let check =
        |received: Received<'_>| verify_received_v2(&key.signer(), &DEPLOYMENT, &CHALLENGE, &request, &received);
    let verified = check(received(None, None)).unwrap();
    let (status, time_ms, head_seq, head) = (200, 1_792_540_800_000, 1_205, HEAD);
    assert_eq!(
        (verified.status, verified.time_ms, verified.head_seq, verified.head),
        (status, time_ms, head_seq, head)
    );
    // The inner hash a fault proof takes is the one the signed digest is over.
    let digest = digest_of_inner(RESPONSE_TAG_V2, &DEPLOYMENT, &HEAD, &verified.inner);
    crate::verify_ecdsa(&key.signer().address(), &digest, &signature).unwrap();
    for (_, header) in fields {
        assert_eq!(check(received(Some(header), None)), Err(ReceivedError::Unsigned(header)), "{header}");
    }
    for (value, header) in
        [("-1", EPOCH_HEADER), ("x", TURN_HEADER), ("1.0", HISTORY_SEQ_HEADER), ("", POSITION_HEADER)]
    {
        assert_eq!(check(received(None, Some((value, header)))), Err(ReceivedError::Malformed(header)), "{value}");
    }
    let position = ReceivedError::Invalid(POSITION_HEADER, "a position up to 65535");
    assert_eq!(check(received(None, Some(("65536", POSITION_HEADER)))), Err(position));
    for value in ["ab", "abababababababababababababababababababababababababababababababab"] {
        let prefix = ReceivedError::Invalid(PREFIX_HEADER, "0x and 64 hex characters");
        assert_eq!(check(received(None, Some((value, PREFIX_HEADER)))), Err(prefix), "{value}");
    }
    assert_eq!(
        check(received(None, Some((other_prefix.as_str(), PREFIX_HEADER)))),
        Err(ReceivedError::Signature(Error::WrongSigner))
    );
    // A v1 answer to a v2 request names no head and is refused, so no server answers a v2 client in version 1.
    let v1 = response_digest(&DEPLOYMENT, &response);
    let (v1_signature, v1_pq) = (key.sign_ecdsa(v1), key.sign_pq(v1));
    let v1_answer = Received {
        signature: Some(&v1_signature),
        pq_signature: Some(&v1_pq),
        epoch: None,
        turn: None,
        position: None,
        history_seq: None,
        prefix: None,
        ..received(None, None)
    };
    assert_eq!(check(v1_answer), Err(ReceivedError::Unsigned(EPOCH_HEADER)));
    assert_eq!(PQ_SIGNATURE_HEADER, "x-engine-signature-pq");
}

#[test]
fn a_prefix_is_0x_and_exactly_64_hex_characters() {
    assert_eq!(parse_prefix(&prefix_hex(&[0xab; 32])), Some([0xab; 32]));
    assert_eq!(parse_prefix(&format!("0x{}", "AB".repeat(32))), Some([0xab; 32]));
    for bad in ["ab".repeat(32), format!("0x{}", "ab".repeat(31)), format!("0x{}a", "ab".repeat(32)), "0x".into()] {
        assert_eq!(parse_prefix(&bad), None, "{bad}");
    }
    let head: Head = serde_json::from_str(&serde_json::to_string(&HEAD).unwrap()).unwrap();
    assert_eq!(head, HEAD);
    assert!(serde_json::from_str::<Head>(r#"{"epoch":3,"turn":0,"position":0,"seq":1,"prefix":"0x00"}"#).is_err());
}

#[test]
fn a_v2_connection_takes_only_v2_frames_naming_their_head() {
    let key = TestKey::new(0x43);
    let connection = Connection::new(CHALLENGE, "/v1/stream?signed=1&version=2");
    let sent = v2_frames(&key, connection, &[HEAD, HEAD, Head { seq: 1_203, prefix: [0xcd; 32], ..HEAD }]);
    let verifier = || FrameVerifier::new_v2(key.signer(), DEPLOYMENT, connection, 1_000);
    let mut ok = verifier();
    assert!(sent.iter().all(|frame| ok.verify(frame, 0).is_ok()));
    assert_eq!(ok.confirmed(), Some(2));

    let v1 = SignedFrame { v: FRAME_VERSION, head: None, ..sent[0].clone() };
    for (what, frame, error) in [
        ("a v1 frame", v1, Error::UnsupportedVersion { got: FRAME_VERSION, want: FRAME_VERSION_V2 }),
        ("no head", SignedFrame { head: None, ..sent[0].clone() }, Error::FrameHead),
        (
            "another prefix",
            SignedFrame { head: Some(Head { prefix: [0; 32], ..HEAD }), ..sent[0].clone() },
            Error::WrongSigner,
        ),
        ("another epoch", SignedFrame { head: Some(Head { epoch: 2, ..HEAD }), ..sent[0].clone() }, Error::WrongSigner),
    ] {
        assert_eq!(verifier().verify(&frame, 0), Err(error), "{what}");
    }
    // A v1 verifier takes no v2 frame, nor a v1 frame naming a head.
    let mut v1_verifier = FrameVerifier::new(key.signer(), DEPLOYMENT, connection, 1_000);
    assert_eq!(
        v1_verifier.verify(&sent[0], 0),
        Err(Error::UnsupportedVersion { got: FRAME_VERSION_V2, want: FRAME_VERSION })
    );
    let digest = frame_digest(&DEPLOYMENT, &connection, &[0; 32], 0, sent[0].time, &sent[0].msg);
    let headed =
        SignedFrame { v: FRAME_VERSION, sig: key.sign_ecdsa(digest), pq: Some(key.sign_pq(digest)), ..sent[0].clone() };
    let mut v1_verifier = FrameVerifier::new(key.signer(), DEPLOYMENT, connection, 1_000);
    assert_eq!(v1_verifier.verify(&headed, 0), Err(Error::FrameHead));
}

#[test]
fn a_v2_frames_json_names_its_head_before_its_message() {
    let key = TestKey::new(0x43);
    let connection = Connection::new(CHALLENGE, "/v1/stream?signed=1&version=2");
    let frame = &v2_frames(&key, connection, &[HEAD])[0];
    let json = serde_json::to_string(frame).unwrap();
    let prefix = prefix_hex(&HEAD.prefix);
    let head = format!(r#""head":{{"epoch":3,"turn":20765,"position":2,"seq":1200,"prefix":"{prefix}"}},"msg""#);
    assert!(json.starts_with(r#"{"v":3,"n":0,"time":1792540800000,"head":"#) && json.contains(&head), "{json}");
    assert_eq!(&serde_json::from_str::<SignedFrame>(&json).unwrap(), frame);
}

// ── Helpers ──

/// A received v2 answer whose headers are `fields`, but with `skip` absent and `replace`'s value for its header, with
/// the ML-DSA half and the echoed challenge `pq` and `challenge`.
fn headers<'a>(
    fields: &[(&'a str, &'static str)],
    (pq, challenge): (&'a str, &'a str),
    skip: Option<&str>,
    replace: Option<(&'a str, &'static str)>,
) -> Received<'a> {
    let value = |header: &str| match replace {
        Some((value, name)) if name == header => Some(value),
        _ => fields.iter().find(|(_, name)| *name == header && skip != Some(header)).map(|(value, _)| *value),
    };
    Received {
        status: 200,
        signature: value(SIGNATURE_HEADER),
        pq_signature: Some(pq),
        time: value(TIME_HEADER),
        seq: value(SEQ_HEADER),
        challenge: Some(challenge),
        epoch: value(EPOCH_HEADER),
        turn: value(TURN_HEADER),
        position: value(POSITION_HEADER),
        history_seq: value(HISTORY_SEQ_HEADER),
        prefix: value(PREFIX_HEADER),
        body: b"{}",
    }
}

fn keccak(bytes: &[u8]) -> [u8; 32] {
    Keccak256::digest(bytes).into()
}

/// What a v2 digest packs between its tag and its inner hash, for `DEPLOYMENT` and `head`.
fn keccak_preimage_after_tag(head: &Head) -> Vec<u8> {
    let mut packed = DEPLOYMENT.chain_id.to_be_bytes().to_vec();
    packed.extend(DEPLOYMENT.vault);
    packed.extend(head.epoch.to_be_bytes());
    packed.extend(head.turn.to_be_bytes());
    packed.extend(head.position.to_be_bytes());
    packed.extend(head.seq.to_be_bytes());
    packed.extend(head.prefix);
    packed
}

/// An account read's answer, its log stored through seq 1,205.
fn response(body: &[u8]) -> Response<'_> {
    Response {
        challenge: CHALLENGE,
        time_ms: 1_792_540_800_000,
        head_seq: 1_205,
        status: 200,
        method: "GET",
        path_and_query: "/v1/accounts/0x01",
        request_body: b"",
        body,
    }
}

/// `key`'s v2 frames on `connection`, one naming each of `heads`, each a chain point.
fn v2_frames(key: &TestKey, connection: Connection, heads: &[Head]) -> Vec<SignedFrame> {
    let mut previous = [0; 32];
    heads
        .iter()
        .enumerate()
        .map(|(n, head)| {
            let (n, time, msg) = (n as u64, 1_792_540_800_000 + n as u64, format!(r#"{{"offset":"{n}:0"}}"#));
            let digest = frame_digest_v2(&DEPLOYMENT, head, &connection, &previous, n, time, &msg);
            previous = digest;
            let (sig, pq) = (key.sign_ecdsa(digest), Some(key.sign_pq(digest)));
            SignedFrame { v: FRAME_VERSION_V2, n, time, head: Some(*head), msg, sig, pq }
        })
        .collect()
}
