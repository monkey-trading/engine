use super::*;
use crate::encode_pq_signature;
use crate::test_keys::TestKey;

const DEPLOYMENT: Deployment = Deployment { chain_id: 31337, vault: [0x5f; 20] };
const CHALLENGE: [u8; 32] = [0xc4; 32];
const STREAM: &str = "/v1/stream?after=1200:3&signed=1&challenge=c4";
/// The heartbeat interval the tests' verifiers expect: one second, as the dev scenario runs.
const HEARTBEAT: u64 = 1_000;
const BUDGET: u64 = HEARTBEAT + PQ_GRACE_MS;

#[test]
fn frames_verify_from_zero_in_order_and_each_point_confirms_every_frame_before_it() {
    let key = TestKey::new(0x43);
    let sent = frames(&key, connection(), 5, 0, |n| n == 0 || n == 3);
    let mut verifier = verifier(&key);
    let mut seen = vec![];
    for frame in &sent {
        assert_eq!(verifier.verify(frame, 0), Ok(()), "frame {}", frame.n);
        seen.push((verifier.confirmed(), verifier.unconfirmed()));
    }
    let expected =
        [(Some(0), None), (Some(0), Some((1, 1))), (Some(0), Some((1, 2))), (Some(3), None), (Some(3), Some((4, 4)))];
    assert_eq!(seen, expected);
}

#[test]
fn a_dropped_repeated_or_reordered_frame_fails_where_it_breaks_the_sequence() {
    let key = TestKey::new(0x43);
    let sent = frames(&key, connection(), 3, 0, every);
    for (what, order, fails_at, error) in [
        ("dropped", vec![0, 2], 1, Error::OutOfSequence { expected: 1, got: 2 }),
        ("repeated", vec![0, 1, 1], 2, Error::OutOfSequence { expected: 2, got: 1 }),
        ("reordered", vec![1, 0], 0, Error::OutOfSequence { expected: 0, got: 1 }),
    ] {
        let mut verifier = verifier(&key);
        for (at, index) in order.into_iter().enumerate() {
            let result = verifier.verify(&sent[index], 0);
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
    let key = TestKey::new(0x43);
    let after_another = Connection::new(CHALLENGE, "/v1/stream?after=1500:0&signed=1&challenge=c4");
    let other_chain = Deployment { chain_id: 1, ..DEPLOYMENT };
    let other_vault = Deployment { vault: [0x60; 20], ..DEPLOYMENT };
    for (what, frame) in [
        ("challenge", frames(&key, Connection { challenge: [0xc5; 32], ..connection() }, 1, 0, every)),
        ("opening request", frames(&key, after_another, 1, 0, every)),
        ("chain id", signed(&key, other_chain, connection(), 1, 0, every)),
        ("vault", signed(&key, other_vault, connection(), 1, 0, every)),
        ("key", frames(&TestKey::new(0x44), connection(), 1, 0, every)),
    ] {
        assert_eq!(verifier(&key).verify(&frame[0], 0), Err(Error::WrongSigner), "a frame for another {what} verified");
    }
}

#[test]
fn a_frame_spliced_in_from_a_second_connection_with_the_same_challenge_and_request_fails() {
    let key = TestKey::new(0x43);
    // Two connections the node opened for the same request, whose frames differ only in time.
    let (first, second) = (frames(&key, connection(), 3, 0, every), frames(&key, connection(), 3, 7, every));
    let mut verifier = self::verifier(&key);
    assert_eq!(verifier.verify(&first[0], 0), Ok(()));
    assert_eq!(verifier.verify(&second[1], 0), Err(Error::WrongSigner));
    // The second connection still verifies on its own.
    let mut verifier = self::verifier(&key);
    assert!(second.iter().all(|frame| verifier.verify(frame, 0).is_ok()));
}

#[test]
fn a_frame_with_an_altered_message_time_or_version_fails() {
    let key = TestKey::new(0x43);
    let frame = frames(&key, connection(), 1, 0, every).remove(0);
    for (what, altered, error) in [
        ("message", SignedFrame { msg: frame.msg.replace("0:0", "0:1"), ..frame.clone() }, Error::WrongSigner),
        ("time", SignedFrame { time: frame.time + 1, ..frame.clone() }, Error::WrongSigner),
        ("version 1", SignedFrame { v: CLASSICAL_FRAME_VERSION, ..frame.clone() }, Error::UnsupportedVersion(1)),
        ("version 3", SignedFrame { v: 3, ..frame.clone() }, Error::UnsupportedVersion(3)),
    ] {
        assert_eq!(verifier(&key).verify(&altered, 0), Err(error), "an altered {what}");
    }
}

#[test]
fn a_point_whose_ml_dsa_signature_is_forged_altered_or_malformed_fails_at_once() {
    let (key, other) = (TestKey::new(0x43), TestKey::new(0x44));
    let sent = frames(&key, connection(), 2, 0, every);
    let digest = |frame: &SignedFrame| frame_digest(&DEPLOYMENT, &connection(), &[0; 32], 0, frame.time, &frame.msg);
    let mut altered = base64_bytes(sent[0].pq.as_deref().unwrap());
    altered[0] ^= 1;
    for (what, pq, error) in [
        ("another key's", Some(other.sign_pq(digest(&sent[0]))), Error::WrongPqSigner),
        ("another frame's", sent[1].pq.clone(), Error::WrongPqSigner),
        ("an altered", Some(encode_pq_signature(&altered)), Error::WrongPqSigner),
        ("a truncated", Some(encode_pq_signature(&altered[..100])), Error::MalformedPqSignature),
        ("a non-base64", Some("!".repeat(4412)), Error::MalformedPqSignature),
    ] {
        let mut verifier = verifier(&key);
        let forged = SignedFrame { pq, ..sent[0].clone() };
        assert_eq!(verifier.verify(&forged, 0), Err(error), "{what} ML-DSA signature");
        assert_eq!(verifier.verify(&sent[0], 0), Err(Error::ConnectionFailed), "{what}: the connection failed");
        assert_eq!(verifier.confirmed(), None, "{what}: nothing confirmed");
    }
}

#[test]
fn an_unconfirmed_frame_waits_for_a_point_the_heartbeat_interval_and_the_grace_at_most() {
    let key = TestKey::new(0x43);
    let sent = frames(&key, connection(), 4, 0, |n| n == 0 || n == 3);
    let mut verifier = verifier(&key);
    assert_eq!(verifier.verify(&sent[0], 0), Ok(()));
    // Confirmed throughout: a silence of any length is no PQ gap.
    assert_eq!(verifier.check(60_000), Ok(()));
    assert_eq!(verifier.verify(&sent[1], 60_000), Ok(()));
    assert_eq!(verifier.verify(&sent[2], 60_000 + BUDGET), Ok(()));
    // Frame 1's deadline is its own arrival's, which frame 2 did not move.
    assert_eq!(verifier.check(60_000 + BUDGET), Ok(()));
    assert_eq!(verifier.check(60_000 + BUDGET + 1), Err(Error::PqDeadline { oldest: 1, budget_ms: BUDGET }));
    assert_eq!(verifier.verify(&sent[3], 60_000 + BUDGET + 1), Err(Error::ConnectionFailed));
    assert_eq!((verifier.confirmed(), verifier.unconfirmed()), (Some(0), Some((1, 2))));

    // A point that arrives after the deadline, with no check in between, fails too.
    let mut verifier = self::verifier(&key);
    for frame in &sent[..3] {
        assert_eq!(verifier.verify(frame, 0), Ok(()));
    }
    let late = Err(Error::PqDeadline { oldest: 1, budget_ms: BUDGET });
    assert_eq!(verifier.verify(&sent[3], BUDGET + 1), late);
}

#[test]
fn a_run_of_unconfirmed_frames_fails_at_the_frame_budget() {
    let key = TestKey::new(0x43);
    let budget = usize::try_from(PQ_FRAME_BUDGET).unwrap();
    let unpointed = frames(&key, connection(), PQ_FRAME_BUDGET + 1, 0, |n| n == 0);
    let mut verifier = verifier(&key);
    for frame in &unpointed[..budget] {
        assert_eq!(verifier.verify(frame, 0), Ok(()), "frame {}", frame.n);
    }
    let oldest = 1;
    assert_eq!(verifier.unconfirmed(), Some((oldest, PQ_FRAME_BUDGET - 1)));
    assert_eq!(verifier.verify(&unpointed[budget], 0), Err(Error::PqFrameBudget { oldest }));

    // The same frames with the last of the budget a point verify.
    let pointed = frames(&key, connection(), PQ_FRAME_BUDGET + 1, 0, |n| n == 0 || n == PQ_FRAME_BUDGET);
    let mut verifier = self::verifier(&key);
    assert!(pointed.iter().all(|frame| verifier.verify(frame, 0).is_ok()));
    assert_eq!((verifier.confirmed(), verifier.unconfirmed()), (Some(PQ_FRAME_BUDGET), None));
}

#[test]
fn a_hybrid_verifier_requires_points_whatever_the_frames_carry() {
    let key = TestKey::new(0x43);
    let stripped: Vec<SignedFrame> =
        frames(&key, connection(), 3, 0, every).into_iter().map(|frame| SignedFrame { pq: None, ..frame }).collect();
    let mut verifier = verifier(&key);
    for (at, frame) in stripped.iter().enumerate() {
        assert_eq!(verifier.verify(frame, 400 * at as u64), Ok(()), "frame {at}: ECDSA alone shows it");
    }
    assert_eq!((verifier.confirmed(), verifier.unconfirmed()), (None, Some((0, 2))));
    assert_eq!(verifier.check(BUDGET + 1), Err(Error::PqDeadline { oldest: 0, budget_ms: BUDGET }));
}

#[test]
fn a_classical_only_verifier_takes_the_alphas_frames_by_ecdsa_alone() {
    let key = TestKey::new(0x43);
    let classical = Signer::classical_only(key.address());
    let alpha: Vec<SignedFrame> = frames(&key, connection(), 3, 0, |_| false)
        .into_iter()
        .map(|frame| SignedFrame { v: CLASSICAL_FRAME_VERSION, ..frame })
        .collect();
    let mut verifier = FrameVerifier::new(classical.clone(), DEPLOYMENT, connection(), HEARTBEAT);
    assert!(alpha.iter().all(|frame| verifier.verify(frame, 0).is_ok()));
    assert_eq!((verifier.confirmed(), verifier.unconfirmed()), (Some(2), None));
    assert_eq!(verifier.check(u64::MAX), Ok(()));

    // It reads no `pq`, so a version-2 frame's, even a malformed one, changes nothing.
    let mut points = frames(&key, connection(), 2, 0, every);
    points[1].pq = Some("not base64".into());
    let mut verifier = FrameVerifier::new(classical, DEPLOYMENT, connection(), HEARTBEAT);
    assert!(points.iter().all(|frame| verifier.verify(frame, 0).is_ok()));
    let unknown = SignedFrame { v: 3, ..frames(&key, connection(), 1, 0, every).remove(0) };
    let mut verifier = FrameVerifier::new(Signer::classical_only(key.address()), DEPLOYMENT, connection(), HEARTBEAT);
    assert_eq!(verifier.verify(&unknown, 0), Err(Error::UnsupportedVersion(3)));
}

#[test]
fn once_a_frame_fails_no_later_frame_verifies() {
    let key = TestKey::new(0x43);
    let sent = frames(&key, connection(), 2, 0, every);
    let mut verifier = verifier(&key);
    let forged = SignedFrame { msg: "{}".into(), ..sent[0].clone() };
    assert_eq!(verifier.verify(&forged, 0), Err(Error::WrongSigner));
    // The genuine frame 0, and then frame 1, would otherwise verify.
    assert_eq!(verifier.verify(&sent[0], 0), Err(Error::ConnectionFailed));
    assert_eq!(verifier.verify(&sent[1], 0), Err(Error::ConnectionFailed));
    assert_eq!(verifier.check(0), Err(Error::ConnectionFailed));
    assert_eq!(verifier.verify_text(&serde_json::to_string(&sent[0]).unwrap(), 0), Err(Error::ConnectionFailed.into()));
}

#[test]
fn a_frame_writes_pq_last_and_only_on_a_point() {
    let key = TestKey::new(0x43);
    let sent = frames(&key, connection(), 2, 0, |n| n == 0);
    let (point, plain) = (serde_json::to_string(&sent[0]).unwrap(), serde_json::to_string(&sent[1]).unwrap());
    assert!(point.ends_with(&format!(r#","sig":"{}","pq":"{}"}}"#, sent[0].sig, sent[0].pq.as_deref().unwrap())));
    assert!(plain.ends_with(&format!(r#","sig":"{}"}}"#, sent[1].sig)) && !plain.contains("pq"));
    let mut verifier = verifier(&key);
    assert_eq!(verifier.verify_text(&point, 0), Ok(sent[0].clone()));
    let unknown = plain.replace(r#""v":2"#, r#""v":2,"extra":1"#);
    assert!(matches!(verifier.verify_text(&unknown, 0), Err(FrameError::NotAFrame(_))));
}

// ── Helpers ──

/// A point on every frame.
fn every(_: u64) -> bool {
    true
}

/// The connection the tests open with `CHALLENGE`.
fn connection() -> Connection {
    Connection::new(CHALLENGE, STREAM)
}

/// A verifier of `key`'s hybrid frames on `connection()`.
fn verifier(key: &TestKey) -> FrameVerifier {
    FrameVerifier::new(key.signer(), DEPLOYMENT, connection(), HEARTBEAT)
}

/// `signed` for `DEPLOYMENT`.
fn frames(
    key: &TestKey,
    connection: Connection,
    count: u64,
    shift: u64,
    point: impl Fn(u64) -> bool,
) -> Vec<SignedFrame> {
    signed(key, DEPLOYMENT, connection, count, shift, point)
}

/// The first `count` frames of `connection` that `key` signs for `deployment`, `shift` milliseconds
/// later than a connection with no shift, with an ML-DSA signature on each frame `point` names.
fn signed(
    key: &TestKey,
    deployment: Deployment,
    connection: Connection,
    count: u64,
    shift: u64,
    point: impl Fn(u64) -> bool,
) -> Vec<SignedFrame> {
    let mut previous = [0; 32];
    (0..count)
        .map(|n| {
            let (time, msg) = (1_792_540_800_000 + shift + n, format!(r#"{{"offset":"{n}:0","type":"command"}}"#));
            let digest = frame_digest(&deployment, &connection, &previous, n, time, &msg);
            previous = digest;
            let pq = point(n).then(|| key.sign_pq(digest));
            SignedFrame { v: FRAME_VERSION, n, time, msg, sig: key.sign_ecdsa(digest), pq }
        })
        .collect()
}

/// The bytes of standard base64 `text`.
fn base64_bytes(text: &str) -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.decode(text).unwrap()
}
