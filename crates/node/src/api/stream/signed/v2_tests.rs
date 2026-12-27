//! V2 frames (`version=2`): each names the history it comes from, serde writes it as the framing does, a v2
//! verifier takes it and a v1 one does not, and a connection with no history to name makes no frame and closes after a
//! bare point over its last one, as a halt does.

use super::*;
use std::time::Duration;

use engine_wire::{FRAME_VERSION_V2, FrameVerifier, Head, MAX_HEARTBEAT_INTERVAL_MS, SignedFrame};

use super::tests::{CHALLENGE, connect, deployment, is_heartbeat, next_text, opened, serve, signer};
use crate::clock::test_clock::TestClock;
use crate::tee::EnclaveKey;
use crate::test_support::{TestSequencer, deposit, dev_config, scratch_dir, trusted};

const HEAD: Head = Head { epoch: 2, turn: 20_765, position: 1, seq: 40, prefix: [0x40; 32] };

#[tokio::test]
async fn a_v2_frame_names_the_history_at_its_signing_as_serde_writes_it() {
    let (history, history_rx) = watch::channel(Some(HEAD));
    let signing = Arc::new(signing().with_history(history_rx));
    let connection = opened("signed=1&version=2");
    let (_, manifest) = watch::channel(Manifest::default());
    let mut framing = Framing::new(signing, connection, manifest, false).v2();
    let mut verifier = FrameVerifier::new_v2(signer(), deployment(), connection, MAX_HEARTBEAT_INTERVAL_MS);
    let later = Head { seq: 41, prefix: [0x41; 32], ..HEAD };
    let mut frames = vec![];
    for (n, head) in [HEAD, HEAD, later].into_iter().enumerate() {
        history.send_replace(Some(head));
        let made = framing.frame(format!(r#"{{"n":{n}}}"#)).unwrap().frame;
        let frame: SignedFrame = serde_json::from_str(&made).unwrap();
        assert_eq!((frame.v, frame.head), (FRAME_VERSION_V2, Some(head)), "frame {n}");
        assert_eq!(serde_json::to_string(&frame).unwrap(), made, "frame {n}: the bytes serde writes");
        assert_eq!(verifier.verify(&frame, 0), Ok(()), "frame {n}");
        assert_eq!(verifier.head(), Some(head), "frame {n}");
        frames.push(frame);
    }
    let mut v1 = FrameVerifier::new(signer(), deployment(), connection, MAX_HEARTBEAT_INTERVAL_MS);
    let refused = engine_wire::Error::UnsupportedVersion { got: FRAME_VERSION_V2, want: engine_wire::FRAME_VERSION };
    assert_eq!(v1.verify(&frames[0], 0), Err(refused), "a v1 verifier takes no v2 frame");
}

#[tokio::test]
async fn a_v2_connection_with_no_history_to_name_makes_no_frame() {
    let (_, manifest) = watch::channel(Manifest::default());
    let signing = Arc::new(signing().with_history(watch::channel(None).1));
    let mut framing = Framing::new(signing.clone(), opened("signed=1&version=2"), manifest.clone(), false).v2();
    assert_eq!(framing.frame("{}".into()), Err(Unsigned::NoHistory));
    // A v1 connection names none and is framed.
    let mut framing = Framing::new(signing, opened("signed=1"), manifest, false);
    assert!(framing.frame("{}".into()).is_ok());
}

#[tokio::test(start_paused = true)]
async fn a_v2_connection_that_loses_its_history_closes_after_a_bare_point_over_its_last_frame() {
    let (history, history_rx) = watch::channel(Some(HEAD));
    let connection = opened("signed=1&version=2");
    let (_, manifest) = watch::channel(Manifest::default());
    let mut framing = Framing::new(Arc::new(signing().with_history(history_rx)), connection, manifest, false).v2();
    let mut verifier = FrameVerifier::new_v2(signer(), deployment(), connection, MAX_HEARTBEAT_INTERVAL_MS);
    for point in [true, false] {
        let frame = verifier.verify_text(&framing.frame("{}".into()).unwrap().frame, 0).unwrap();
        assert_eq!(frame.pq.is_some(), point);
    }
    assert_eq!(verifier.unconfirmed(), Some((1, 1)));
    history.send_replace(None);
    assert_eq!(framing.frame("{}".into()), Err(Unsigned::NoHistory));
    let mut sent: Vec<axum::extract::ws::Message> = Vec::new();
    halted(&mut sent, &mut framing, (Unsigned::NoHistory, None), Duration::from_secs(1)).await;
    let [axum::extract::ws::Message::Text(text)] = sent.as_slice() else { panic!("{sent:?}") };
    assert_eq!(verifier.confirm_text(text, 0).unwrap().n, 1, "the point covers the last v2 frame");
    assert_eq!((verifier.confirmed(), verifier.unconfirmed()), (Some(1), None));
}

#[tokio::test]
async fn a_v2_stream_frames_every_message_naming_the_released_history() {
    let dir = scratch_dir("signed-stream-v2");
    let node = TestSequencer::start_legacy(&dir, 1024);
    for n in 0..3 {
        node.submit(deposit(1, &format!("dep-{n}"))).await;
    }
    let addr = serve(&node, &dir, Duration::from_secs(5)).await;
    let query = format!("from=0&signed=1&version=2&challenge={CHALLENGE}");
    let mut ws = connect(addr, &query).await;
    let mut verifier = FrameVerifier::new_v2(signer(), deployment(), opened(&query), MAX_HEARTBEAT_INTERVAL_MS);
    let released = node.history.borrow().expect("the deposits are released");
    let mut messages = 0;
    while messages < 3 {
        let frame: SignedFrame = serde_json::from_str(&next_text(&mut ws).await).unwrap();
        assert_eq!(verifier.verify(&frame, 0), Ok(()), "frame {}", frame.n);
        let head = frame.head.expect("a v2 frame names its history");
        assert!(head.seq >= released.seq && head.epoch == released.epoch, "frame {}: {head:?}", frame.n);
        messages += usize::from(!is_heartbeat(&frame));
    }
}

#[tokio::test]
async fn a_recovered_sequencer_names_the_history_it_recovered_before_its_first_command() {
    let dir = scratch_dir("signed-stream-v2-recovered");
    let node = TestSequencer::start(&dir, 1024);
    node.submit(deposit(1, "dep-0")).await;
    node.stop().await;
    let (stream, _) = tokio::sync::broadcast::channel(16);
    let (withdrawals, _) = tokio::sync::mpsc::unbounded_channel();
    let cfg = crate::test_support::sequencer_config(&dir, watch::channel(Manifest::default()).0);
    let key = Arc::new(EnclaveKey::test_key());
    let seq = crate::sequencer::Sequencer::recover(cfg, key, stream, withdrawals).unwrap();
    let recovered = *seq.history().borrow();
    let recovered = recovered.expect("v2 answers name the recovered head before any batch is released");
    assert!(recovered.seq <= seq.last_seq().unwrap(), "{recovered:?}");
}

// ── Helpers ──

/// The dev config's answer signing by the published mock enclave key.
fn signing() -> Signing {
    let cfg = dev_config();
    let time = trusted(Arc::new(TestClock::default()));
    let vault = cfg.custody.vault.parse().unwrap();
    Signing::new(Arc::new(EnclaveKey::test_key()), cfg.custody.chain_id, vault, cfg.api.heartbeat_interval, time)
}
