//! A chain point the operator's stream carries reaches a proof: a step holds the frame its follower hands over, and the
//! poll's proving judges it at once against a head of its epoch that names another link at its seq.

use alloy::sol_types::SolCall;

use super::copy::{DOMAIN, open};
use super::poll::{config, ticks, watcher};
use super::prove::{Proving, head, observed, prover};
use crate::liveness::link::frames::KeptFrame;
use crate::tee::EnclaveKey;
use crate::test_support::scratch_dir;
use crate::watch::check::Held;
use crate::watch::prove::artefact::commitCall;

#[tokio::test(flavor = "multi_thread")]
async fn a_chain_point_the_stream_hands_over_is_proven_against_a_head_naming_another_link() {
    let (operator, dir) = (scratch_dir("watch-stream-frame-operator"), scratch_dir("watch-stream-frame-data"));
    ticks(&operator, 2).await;
    // A seq past the copy's tip, so the frame and the head are judged against each other alone.
    let at = open(&operator).last_seq().unwrap() + 100;
    let cfg = config(&dir);
    let mut watcher = watcher(&cfg, &operator, Proving::new(observed(None), true), 0);
    watcher.prover = Some(prover(&cfg));
    let (frames, received) = tokio::sync::mpsc::unbounded_channel();
    watcher.frame_rx = Some(received);
    // The frame names the turn and position the head does, so a proof of the pair pays.
    let named = engine_wire::Head { epoch: 1, turn: 7, position: 1, seq: at, prefix: [0xa1; 32] };
    let (inner, deployment) =
        ([0x99; 32], engine_wire::Deployment { chain_id: DOMAIN.chain_id, vault: DOMAIN.vault.0 });
    let digest = engine_wire::digest_of_inner(engine_wire::FRAME_TAG_V2, &deployment, &named, &inner);
    let signed = EnclaveKey::test_key().sign_hybrid(digest).unwrap();
    frames.send(KeptFrame { head: named, inner, sig: signed.ecdsa, pq: signed.pq }).unwrap();
    watcher.heads.keep(head(at, 0xb2));
    watcher.step().await.unwrap();
    assert_eq!(watcher.frames.at(1, at).len(), 1, "the step holds the chain point the stream handed over");
    let sent = watcher.chain.sent.lock().unwrap().clone();
    assert!(sent.first().is_some_and(|sent| commitCall::abi_decode(sent).is_ok()), "the pair's commitment: {sent:?}");
}
