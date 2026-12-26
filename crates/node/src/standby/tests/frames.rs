//! A follower whose link asks for v2 frames, as the watcher's does, opens its stream with `version=2` and hands the link
//! each frame a chain point signs, itself or a bare point over it, whose inner hash gives the digest its halves sign, as
//! `FaultProof` reads it; a member's
//! link asks for none; and a stream that ended with no frame has the follower follow on version 1 for a while, while
//! one held open on bare heads alone, as through a trusted-time halt, does not.

use super::*;

use crate::liveness::link::Copy;
use crate::liveness::link::frames::KeptFrame;
use crate::standby::follow::follow_until;

/// What the stand-in operator does with a connection.
#[derive(Clone, Copy)]
enum Answer {
    /// Two v2 heartbeats, each a chain point, naming `HEAD`.
    Frames,
    /// Two v2 heartbeats naming `HEAD` with their ECDSA halves alone, then a bare chain point over the second.
    BarePoint,
    /// Closes the stream at once.
    Closes,
    /// Drops the connection with no close, as an operator that names no history does.
    Drops,
    /// Refuses the request, as an operator on a release from before version 2 does.
    Refuses,
    /// Sends a bare signed head and drops the connection, as an operator with a head but no history to name may.
    HeadThenDrops,
    /// Sends a bare signed head and holds the connection open, as an operator through a trusted-time halt does.
    HeadThenHolds,
}

const HEAD: engine_wire::Head = engine_wire::Head { epoch: 3, turn: 5, position: 1, seq: 0, prefix: [7; 32] };

/// A stand-in operator on a loopback port that answers one connection as `answer` says, and reports the request.
async fn operator(answer: Answer) -> (u16, tokio::task::JoinHandle<()>, tokio::sync::oneshot::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (request_tx, request_rx) = tokio::sync::oneshot::channel::<String>();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (path_tx, path_rx) = tokio::sync::oneshot::channel::<String>();
        #[allow(clippy::result_large_err)]
        let callback =
            move |request: &tokio_tungstenite::tungstenite::handshake::server::Request,
                  response: tokio_tungstenite::tungstenite::handshake::server::Response| {
                let _ = path_tx.send(request.uri().path_and_query().map(|q| q.as_str().to_owned()).unwrap_or_default());
                match answer {
                    Answer::Refuses => {
                        let body = Some("unknown field `version`".to_owned());
                        Err(tokio_tungstenite::tungstenite::http::Response::builder().status(400).body(body).unwrap())
                    }
                    _ => Ok(response),
                }
            };
        let accepted = tokio_tungstenite::accept_hdr_async(stream, callback).await;
        let path = path_rx.await.unwrap();
        let _ = request_tx.send(path.clone());
        let Ok(mut ws) = accepted else { return };
        match answer {
            Answer::Closes => {
                let _ = ws.close(None).await;
                return;
            }
            // The connection drops with the task, with no close.
            Answer::Drops | Answer::Refuses => return,
            Answer::HeadThenDrops | Answer::HeadThenHolds => {
                let (_, head) = super::heads::message(&config(), super::heads::head_v2());
                let _ = ws.send(Message::text(head.to_string())).await;
                if let Answer::HeadThenHolds = answer {
                    let _ = futures_util::StreamExt::next(&mut ws).await;
                }
                return;
            }
            Answer::Frames | Answer::BarePoint => {}
        }
        let challenge = path.split('&').find_map(|part| part.strip_prefix("challenge=")).unwrap();
        let connection = Connection::new(engine_wire::parse_challenge(challenge).unwrap(), &path);
        let (key, mut previous, time) = (EnclaveKey::test_key(), [0u8; 32], 1_700_000_000_000u64);
        for n in 0..2 {
            let msg = r#"{"type":"heartbeat","head":null}"#.to_owned();
            let digest = engine_wire::frame_digest_v2(&DEPLOYMENT, &HEAD, &connection, &previous, n, time, &msg);
            let signed = key.sign_hybrid(digest).unwrap();
            let (sig, pq) = (signed.ecdsa, matches!(answer, Answer::Frames).then_some(signed.pq));
            let frame = SignedFrame { v: engine_wire::FRAME_VERSION_V2, n, time, head: Some(HEAD), msg, sig, pq };
            previous = digest;
            if ws.send(Message::text(serde_json::to_string(&frame).unwrap())).await.is_err() {
                return;
            }
        }
        if let Answer::BarePoint = answer {
            let point = engine_wire::BarePoint { n: 1, pq: key.sign_pq(previous).unwrap() };
            let _ = ws.send(Message::text(serde_json::to_string(&point).unwrap())).await;
        }
        let _ = futures_util::StreamExt::next(&mut ws).await;
    });
    (port, server, request_rx)
}

/// One stint against a stand-in that answers as `answer` says, with `link`: the request it sent, and how it ended.
async fn stint(name: &str, answer: Answer, link: &Copy) -> (String, anyhow::Result<Option<Offset>>) {
    let dir = scratch_dir(name);
    let (mut writer, mut copied) = open_copy(&dir, 100, Chain::new(DOMAIN, enclave())).unwrap();
    let (port, server, request) = operator(answer).await;
    let (cfg, followed, signer) = (config(), Followed::from_standby(&standby_section(port)), enclave_signer());
    let budget = (Duration::from_millis(1_500), None);
    let ended = follow_until(&mut writer, &mut copied, &cfg, (&followed, &signer), budget, None, Some(link)).await;
    // The stand-in reports the request whatever it answers, so it is awaited before the stand-in stops.
    let request = request.await.unwrap();
    server.abort();
    (request, ended)
}

#[tokio::test]
async fn a_link_that_asks_for_frames_opens_version_2_and_is_handed_each_chain_point_as_its_halves_sign_it() {
    let link = Copy::default();
    let mut frames = link.deliver_frames();
    let (request, ended) = stint("standby-frames-v2", Answer::Frames, &link).await;
    assert!(request.contains("&version=2"), "{request}");
    ended.unwrap();
    let kept: Vec<KeptFrame> = std::iter::from_fn(|| frames.try_recv().ok()).collect();
    assert_eq!(kept.len(), 2, "each chain point is handed on");
    let address = EnclaveKey::test_key().address();
    for frame in kept {
        assert_eq!(frame.head, HEAD);
        // The digest `FaultProof` recomputes from the frame's fields and inner hash is the one its halves sign.
        let digest = engine_wire::digest_of_inner(engine_wire::FRAME_TAG_V2, &DEPLOYMENT, &frame.head, &frame.inner);
        engine_wire::verify_ecdsa(&address, &digest, &frame.sig).expect("the ECDSA half signs the digest");
        engine_wire::verify_hybrid(&enclave_signer(), &digest, &frame.sig, Some(&frame.pq)).expect("both halves");
    }
}

#[tokio::test]
async fn a_frame_a_bare_point_confirms_is_handed_on_with_the_points_ml_dsa_half() {
    let link = Copy::default();
    let mut frames = link.deliver_frames();
    let (_, ended) = stint("standby-frames-bare-point", Answer::BarePoint, &link).await;
    ended.unwrap();
    let kept: Vec<KeptFrame> = std::iter::from_fn(|| frames.try_recv().ok()).collect();
    assert_eq!(kept.len(), 1, "the frame the point is over, and not the one before it");
    let digest = engine_wire::digest_of_inner(engine_wire::FRAME_TAG_V2, &DEPLOYMENT, &kept[0].head, &kept[0].inner);
    engine_wire::verify_hybrid(&enclave_signer(), &digest, &kept[0].sig, Some(&kept[0].pq)).expect("both halves");
}

#[tokio::test]
async fn a_members_link_asks_for_no_frames() {
    let (request, _) = stint("standby-frames-member", Answer::Closes, &Copy::default()).await;
    assert!(!request.contains("version"), "{request}");
}

#[tokio::test]
async fn a_stream_that_cannot_carry_frames_has_the_follower_follow_on_version_1_for_a_while() {
    let cases = [
        ("standby-frames-refused", Answer::Refuses),
        ("standby-frames-closed", Answer::Closes),
        ("standby-frames-dropped", Answer::Drops),
        ("standby-frames-head-dropped", Answer::HeadThenDrops),
    ];
    for (name, answer) in cases {
        let link = Copy::default();
        let _frames = link.deliver_frames();
        assert!(link.wants_frames());
        let (request, ended) = stint(name, answer, &link).await;
        assert!(request.contains("&version=2"), "{request}");
        assert!(ended.is_err(), "a stint that took nothing failed");
        assert!(!link.wants_frames(), "the next stint follows on version 1");
        let (request, _) = stint(&format!("{name}-after"), Answer::Closes, &link).await;
        assert!(!request.contains("version"), "{request}");
    }
}

#[tokio::test]
async fn a_v2_stream_held_open_with_bare_heads_alone_keeps_asking_for_frames() {
    let link = Copy::default();
    let _frames = link.deliver_frames();
    let (request, _) = stint("standby-frames-head-held", Answer::HeadThenHolds, &link).await;
    assert!(request.contains("&version=2"), "{request}");
    assert!(link.wants_frames(), "a halt's bare heads are no sign the operator cannot name its history");
}
