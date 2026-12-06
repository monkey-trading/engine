//! Where a signed connection's ML-DSA chain points go: every heartbeat, the close, and a data frame
//! once a second or `PQ_POINT_FRAMES` frames have passed since the last, with no frame held back.

use std::time::Duration;

use engine_wire::{FrameVerifier, MAX_HEARTBEAT_INTERVAL_MS, PQ_POINT_FRAMES, PQ_POINT_INTERVAL_MS};

use super::tests::signer;
use super::*;
use crate::clock::test_clock::TestClock;
use crate::test_support::{dev_config, signing, signing_with, trusted};

#[tokio::test(start_paused = true)]
async fn a_data_frame_is_a_point_once_a_second_or_the_point_frames_have_passed() {
    let mut framing = framing();
    let mut verifier = verifier();
    let mut point = |framing: &mut Framing, msg: &str| {
        let frame = framing.frame(msg.to_owned()).unwrap();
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
        let data = verifier.verify_text(&framing.frame("{}".into()).unwrap(), 0).unwrap();
        assert_eq!(data.pq.is_some(), beat == 0, "heartbeat {beat}");
        let heartbeat = verifier.verify_text(&framing.next_heartbeat().await.unwrap(), 0).unwrap();
        assert!(heartbeat.msg.starts_with(r#"{"type":"heartbeat""#) && heartbeat.pq.is_some(), "{heartbeat:?}");
        assert_eq!(verifier.unconfirmed(), None, "a heartbeat confirms every frame before it");
    }
    assert!(verifier.verify_text(&framing.frame("{}".into()).unwrap(), 0).unwrap().pq.is_none());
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
        let frame = verifier.verify_text(&framing.frame("{}".into()).unwrap(), 0).unwrap();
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

// ── Helpers ──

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
