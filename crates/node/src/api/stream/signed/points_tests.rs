//! Where a signed connection's ML-DSA chain points go: every heartbeat, the close, a data frame once a
//! second, `PQ_POINT_FRAMES` frames or `PQ_POINT_BYTES` have passed since the last, and a long message
//! alone after a bare point, with no frame held back; and a bare point at a trusted-time halt.

use std::time::Duration;

use engine_wire::{
    FrameVerifier, MAX_HEARTBEAT_INTERVAL_MS, PQ_GRACE_MS, PQ_POINT_BYTES, PQ_POINT_FRAMES, PQ_POINT_INTERVAL_MS,
};

use super::tests::{held, signer};
use super::*;
use crate::clock::test_clock::TestClock;
use crate::test_support::{dev_config, signing, signing_with, trusted};

#[tokio::test(start_paused = true)]
async fn a_data_frame_is_a_point_once_a_second_or_the_point_frames_have_passed() {
    let mut framing = framing();
    let mut verifier = verifier();
    let mut point = |framing: &mut Framing, msg: &str| {
        let frame = framing.frame(msg.to_owned()).unwrap().frame;
        verifier.verify_text(&frame, 0).unwrap().pq.is_some()
    };
    assert!(point(&mut framing, "{}"), "the connection's first frame is a point");
    tokio::time::advance(Duration::from_millis(PQ_POINT_INTERVAL_MS - 1)).await;
    assert!(!point(&mut framing, "{}"), "a frame within a second of the point is none");
    tokio::time::advance(Duration::from_millis(1)).await;
    assert!(point(&mut framing, "{}"), "the frame a second after the point is one");
    // Within the second, the frame `PQ_POINT_FRAMES` places after the point is the next.
    let points: Vec<bool> = (1..=PQ_POINT_FRAMES + 1).map(|_| point(&mut framing, "{}")).collect();
    let at = |n: u64| points[usize::try_from(n - 1).unwrap()];
    assert!((1..PQ_POINT_FRAMES).all(|n| !at(n)) && at(PQ_POINT_FRAMES) && !at(PQ_POINT_FRAMES + 1));
}

#[tokio::test(start_paused = true)]
async fn every_heartbeat_and_the_close_is_a_point() {
    let mut framing = framing();
    let mut verifier = verifier();
    for beat in 0..3 {
        // A data frame before each heartbeat: the connection's first is a point, and those right after a
        // heartbeat are none.
        let data = verifier.verify_text(&framing.frame("{}".into()).unwrap().frame, 0).unwrap();
        assert_eq!(data.pq.is_some(), beat == 0, "heartbeat {beat}");
        let heartbeat = verifier.verify_text(&framing.next_heartbeat().await.unwrap().frame, 0).unwrap();
        assert!(heartbeat.msg.starts_with(r#"{"type":"heartbeat""#) && heartbeat.pq.is_some(), "{heartbeat:?}");
        assert_eq!(verifier.unconfirmed(), None, "a heartbeat confirms every frame before it");
    }
    assert!(verifier.verify_text(&framing.frame("{}".into()).unwrap().frame, 0).unwrap().pq.is_none());
    let close = verifier.verify_text(&framing.close("the server stopped").unwrap(), 0).unwrap();
    assert_eq!(close.msg, r#"{"type":"close","reason":"the server stopped"}"#);
    assert!(close.pq.is_some());
    assert_eq!((verifier.confirmed(), verifier.unconfirmed()), (Some(close.n), None));
}

#[tokio::test(start_paused = true)]
async fn a_halt_sends_a_bare_point_over_the_last_frame_and_none_after_it() {
    let clock = std::sync::Arc::new(TestClock::default());
    let (_, manifest) = watch::channel(crate::log::Manifest::default());
    let mut framing = Framing::new(signing_with(trusted(clock.clone())), opened(), manifest, false);
    let mut verifier = verifier();
    for point in [true, false] {
        let frame = verifier.verify_text(&framing.frame("{}".into()).unwrap().frame, 0).unwrap();
        assert_eq!(frame.pq.is_some(), point);
    }
    assert_eq!(verifier.unconfirmed(), Some((1, 1)));
    // Trusted time no longer bounds the host clock: no frame is signed, but the last one is confirmed.
    clock.skew(3_600_000);
    assert_eq!(framing.frame("{}".into()), Err(Unsigned::Time));
    let mut sent: Vec<axum::extract::ws::Message> = Vec::new();
    halted(&mut sent, &mut framing, (Unsigned::Time, None), Duration::from_secs(1)).await;
    let [axum::extract::ws::Message::Text(text)] = sent.as_slice() else { panic!("{sent:?}") };
    assert_eq!(verifier.confirm_text(text, 0).unwrap().n, 1);
    assert_eq!((verifier.confirmed(), verifier.unconfirmed()), (Some(1), None));
    assert_eq!(framing.bare_point(), None, "the last frame is a point already");
}

#[tokio::test(start_paused = true)]
async fn a_data_frame_is_a_point_once_the_point_bytes_have_passed_since_the_last() {
    let mut framing = framing();
    let mut verifier = verifier();
    let quarter = log_message(1, PQ_POINT_BYTES / 4);
    let mut point = |framing: &mut Framing| {
        let framed = framing.frame(quarter.clone()).unwrap();
        assert_eq!(framed.before, None, "a message under PQ_POINT_BYTES goes after the frames before it");
        verifier.verify_text(&framed.frame, 0).unwrap().pq.is_some()
    };
    // The first frame is a point; the fourth after it brings the messages since to PQ_POINT_BYTES.
    let points: Vec<bool> = (0..9).map(|_| point(&mut framing)).collect();
    assert_eq!(points, [true, false, false, false, true, false, false, false, true]);
}

/// A message long enough that a slow client's transfer of it outlasts the heartbeat interval and the
/// grace goes alone: the frame before it is confirmed before the transfer starts, and it is confirmed as
/// it arrives, on its connection and on one resumed at it.
#[tokio::test(start_paused = true)]
async fn a_long_message_goes_alone_so_a_slow_client_confirms_every_frame_in_time() {
    let mut framing = framing();
    let mut verifier = verifier();
    verifier.verify_text(&framing.frame(log_message(1, 10)).unwrap().frame, 0).unwrap();
    let second = framing.frame(log_message(2, 10)).unwrap();
    verifier.verify_text(&second.frame, 100).unwrap();
    assert_eq!(verifier.unconfirmed(), Some((1, 1)));
    let long = log_message(3, PQ_POINT_BYTES);
    let framed = framing.frame(long.clone()).unwrap();
    let before = framed.before.as_deref().expect("a bare point over frame 1 goes first");
    assert_eq!(verifier.confirm_text(before, 150).unwrap().n, 1);
    assert_eq!(verifier.confirmed_offset(), Some("2:0"));
    // Its transfer takes a second past the deadline, and nothing waits for a point meanwhile.
    let arrives = 150 + MAX_HEARTBEAT_INTERVAL_MS + PQ_GRACE_MS + 1_000;
    for now in (150..arrives).step_by(250) {
        verifier.check(now).unwrap();
    }
    assert!(verifier.verify_text(&framed.frame, arrives).unwrap().pq.is_some(), "it is a point itself");
    assert_eq!((verifier.confirmed(), verifier.unconfirmed()), (Some(2), None));
    assert_eq!(verifier.confirmed_offset(), Some("3:0"));
    // Without the bare point, frame 1 would wait through the transfer and fail the connection.
    let (frames, mut unpointed) = (framing_again(&[1, 2]), self::verifier());
    unpointed.verify_text(&frames[0], 0).unwrap();
    unpointed.verify_text(&frames[1], 100).unwrap();
    assert!(unpointed.check(100 + MAX_HEARTBEAT_INTERVAL_MS + PQ_GRACE_MS + 1).is_err());

    // A connection that failed during the transfer resumes after the bare point's offset, at the long
    // message, which goes first on the new connection and is confirmed as it arrives.
    let mut resumed = self::framing();
    let mut verifier = self::verifier();
    let framed = resumed.frame(long).unwrap();
    assert_eq!(framed.before, None, "no frame before it on the new connection");
    for now in (0..arrives).step_by(250) {
        verifier.check(now).unwrap();
    }
    assert!(verifier.verify_text(&framed.frame, arrives).unwrap().pq.is_some());
    assert_eq!(verifier.confirmed_offset(), Some("3:0"));
}

/// A long message that trusted time stops framing leaves the point state as it was, so the halt's bare
/// point, over the last frame sent, still goes out, once.
#[tokio::test(start_paused = true)]
async fn a_halt_at_a_long_message_still_sends_the_bare_point_over_the_last_frame() {
    let clock = std::sync::Arc::new(TestClock::default());
    let (_, manifest) = watch::channel(crate::log::Manifest::default());
    let mut framing = Framing::new(signing_with(trusted(clock.clone())), opened(), manifest, false);
    let mut verifier = verifier();
    for msg in [log_message(1, 10), log_message(2, 10)] {
        verifier.verify_text(&framing.frame(msg).unwrap().frame, 0).unwrap();
    }
    clock.skew(3_600_000);
    assert_eq!(framing.frame(log_message(3, PQ_POINT_BYTES)), Err(Unsigned::Time));
    let mut sent: Vec<axum::extract::ws::Message> = Vec::new();
    halted(&mut sent, &mut framing, (Unsigned::Time, None), Duration::from_secs(1)).await;
    let [axum::extract::ws::Message::Text(text)] = sent.as_slice() else { panic!("{sent:?}") };
    assert_eq!(verifier.confirm_text(text, 0).unwrap().n, 1);
    assert_eq!((verifier.confirmed(), verifier.unconfirmed()), (Some(1), None));
}

/// A connection with heads sends a bare point over its last frame as trusted time halts its heartbeat,
/// and then skips heartbeats with no second point while its heads go out bare.
#[tokio::test(start_paused = true)]
async fn a_halt_on_a_connection_with_heads_sends_one_bare_point_and_keeps_its_heads() {
    let clock = std::sync::Arc::new(TestClock::default());
    let (heads, heads_rx) = watch::channel(None);
    let signing = signing_with(trusted(clock.clone()));
    let signing = std::sync::Arc::into_inner(signing).expect("one owner");
    let gate = crate::liveness::Gate::default();
    let signing = signing.with_liveness(gate, heads_rx, watch::channel(None).1);
    let (_, manifest) = watch::channel(crate::log::Manifest::default());
    let mut framing = Framing::new(std::sync::Arc::new(signing), opened(), manifest, true);
    let mut verifier = verifier();
    // The first heartbeat, due at once, is a point; a frame after it is not.
    verifier.verify_text(&framing.next_heartbeat().await.unwrap().frame, 0).unwrap();
    verifier.verify_text(&framing.frame("{}".into()).unwrap().frame, 0).unwrap();
    assert_eq!(verifier.unconfirmed(), Some((1, 1)));
    clock.skew(3_600_000);
    let due = dev_config().api.heartbeat_interval * 2;
    let point = tokio::time::timeout(due, framing.next_heartbeat()).await.expect("a bare point at the halt").unwrap();
    assert_eq!(point.before, None);
    assert_eq!(verifier.confirm_text(&point.frame, 0).unwrap().n, 1);
    assert_eq!((verifier.confirmed(), verifier.unconfirmed()), (Some(1), None));
    // Heartbeats fall due through the halt and are skipped; the next message is a bare head, no point.
    tokio::time::advance(dev_config().api.heartbeat_interval * 3).await;
    heads.send_replace(Some(held(8)));
    let next: serde_json::Value = serde_json::from_str(&framing.next_heartbeat().await.unwrap().frame).unwrap();
    assert_eq!((next["type"].as_str(), next.get("sig")), (Some("log_head"), None), "a bare head: {next}");
}

// ── Helpers ──

/// A log message at seq `seq`, as the stream writes one, whose escaped JSON is at least `len` bytes.
fn log_message(seq: u64, len: usize) -> String {
    format!(r#"{{"offset":"{seq}:0","pad":"{}"}}"#, "a".repeat(len))
}

/// The frames of messages at `seqs` on a fresh connection, none of them long.
fn framing_again(seqs: &[u64]) -> Vec<String> {
    let mut framing = framing();
    seqs.iter().map(|seq| framing.frame(log_message(*seq, 10)).unwrap().frame).collect()
}

/// Framing for `GET /v1/stream?signed=1`, signed as the dev config signs.
fn framing() -> Framing {
    let (_, manifest) = watch::channel(crate::log::Manifest::default());
    Framing::new(signing(), opened(), manifest, false)
}

/// A verifier of `framing`'s connection under the published mock key's hybrid identity.
fn verifier() -> FrameVerifier {
    let cfg = dev_config();
    let vault = cfg.custody.vault.parse::<engine_core::types::AccountId>().unwrap().0;
    let deployment = engine_wire::Deployment { chain_id: cfg.custody.chain_id, vault };
    FrameVerifier::new(signer(), deployment, opened(), MAX_HEARTBEAT_INTERVAL_MS)
}

/// The connection the tests' frames are on.
fn opened() -> Connection {
    Connection::new([0x8f; 32], "/v1/stream?signed=1")
}
