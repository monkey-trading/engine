//! A link signed again in a later signer epoch, and the calls its earlier copies may still send. Each such call that
//! lands moves the checkpoint holding the nonce on, however many epochs and reservations the nonce has passed through.
//! A checkpoint over a copy another relayer posted takes the refused copy's nonce.

use super::supersede::{MAX_INTERVAL, signed};
use super::*;
use crate::checkpoints::Superseded;
use crate::checkpoints::rpc::submission::tests::fakes::CHAIN_TIME;

/// A link superseded in two epochs in turn hands its nonce on with both earlier copies' calls. When the first copy's
/// send lands, reverting, the third copy takes the next nonce.
#[tokio::test]
async fn a_send_of_a_link_superseded_twice_moves_the_third_copy_on() {
    let dir = scratch_dir("submission-resigned-twice");
    fs::create_dir_all(&dir).unwrap();
    let server = Server::start(&dir).await;
    let chain = rpc(&server.url, &dir).with_max_interval(Some(MAX_INTERVAL));
    let copies = copies();
    let copy = |epoch: usize| &copies[epoch - 1];
    server.state.lock().unwrap().lose_response = true;
    assert!(chain.post(copy(1)).await.is_err(), "the send's answer is lost");
    next_epoch(&server, 2);
    assert!(chain.post(copy(1)).await.unwrap_err().is::<Superseded>());
    chain.post(copy(2)).await.unwrap();
    next_epoch(&server, 3);
    assert!(chain.post(copy(2)).await.unwrap_err().is::<Superseded>());
    {
        // The first copy's send lands, reverting.
        let mut state = server.state.lock().unwrap();
        (state.consumer, state.latest_nonce, state.pending_nonce) = (Some(state.sent[0].clone()), 8, 8);
    }
    chain.post(copy(3)).await.unwrap();
    let sent = server.state.lock().unwrap().sent.clone();
    assert_eq!(sent.last().unwrap()["nonce"].as_str(), Some("0x8"), "the third copy takes the next nonce");
}

/// A link signed again takes its earlier copy's nonce with that copy's call. Another relayer posts the link, and the
/// checkpoint over it reuses the free nonce with the call still kept. When the earlier copy's send then lands,
/// reverting, that checkpoint moves to the next nonce.
#[tokio::test]
async fn a_reused_nonce_keeps_a_superseded_call_until_it_is_consumed() {
    let dir = scratch_dir("submission-resigned-reused");
    fs::create_dir_all(&dir).unwrap();
    let server = Server::start(&dir).await;
    let chain = rpc(&server.url, &dir).with_max_interval(Some(MAX_INTERVAL));
    let copies = copies();
    let copy = |epoch: usize| &copies[epoch - 1];
    server.state.lock().unwrap().lose_response = true;
    assert!(chain.post(copy(1)).await.is_err(), "the send's answer is lost");
    next_epoch(&server, 2);
    assert!(chain.post(copy(1)).await.unwrap_err().is::<Superseded>());
    chain.post(copy(2)).await.unwrap();
    posted_elsewhere(&server, copy(2));
    let next = signed(2 * MAX_INTERVAL - 1, parent(copy(2)), CHAIN_TIME * 1000, 2);
    chain.post(&next).await.unwrap();
    assert_eq!(server.state.lock().unwrap().sent.last().unwrap()["nonce"].as_str(), Some("0x7"), "the free nonce");
    assert_eq!(read_record(&dir)["superseded_calls"].as_array().map(Vec::len), Some(1), "the first copy's call");
    {
        // The first copy's send lands, reverting.
        let mut state = server.state.lock().unwrap();
        (state.consumer, state.latest_nonce, state.pending_nonce) = (Some(state.sent[0].clone()), 8, 8);
    }
    chain.post(&next).await.unwrap();
    let sent = server.state.lock().unwrap().sent.clone();
    assert_eq!(sent.last().unwrap()["nonce"].as_str(), Some("0x8"), "the checkpoint over the link moves on");
}

/// A link superseded for its past epoch before any send, whose copy signed again another relayer posted and the vault
/// finalized: the checkpoint over that copy takes the refused copy's nonce, as progress past it.
#[tokio::test]
async fn a_checkpoint_over_a_copy_another_relayer_posted_takes_the_refused_ones_nonce() {
    let dir = scratch_dir("submission-resigned-elsewhere");
    fs::create_dir_all(&dir).unwrap();
    let server = Server::start(&dir).await;
    next_epoch(&server, 2);
    let chain = rpc(&server.url, &dir).with_max_interval(Some(MAX_INTERVAL));
    let copies = copies();
    let copy = |epoch: usize| &copies[epoch - 1];
    assert!(chain.post(copy(1)).await.unwrap_err().is::<Superseded>(), "its epoch is past");
    posted_elsewhere(&server, copy(2));
    chain.post(copy(2)).await.unwrap();
    chain.post(&signed(2 * MAX_INTERVAL - 1, parent(copy(2)), CHAIN_TIME * 1000, 2)).await.unwrap();
    let sent = server.state.lock().unwrap().sent.clone();
    let nonces: Vec<_> = sent.iter().map(|tx| tx["nonce"].as_str().unwrap()).collect();
    assert_eq!(nonces, ["0x7"], "only the checkpoint over the copy is sent, at the refused copy's nonce");
}

// ── Helpers ──

/// The first link of the cap over no checkpoint, signed under epochs 1, 2 and 3 in turn. Each is signed once, as the
/// ML-DSA half of a signature is hedged and two signings of one checkpoint differ.
fn copies() -> Vec<Checkpoint> {
    (1..=3).map(|epoch| signed(MAX_INTERVAL - 1, CheckpointParent::default(), CHAIN_TIME * 1000, epoch)).collect()
}

/// `checkpoint` as a parent.
fn parent(checkpoint: &Checkpoint) -> CheckpointParent {
    CheckpointParent { has_checkpoint: true, seq: checkpoint.seq, root: checkpoint.root.parse().unwrap() }
}

/// Moves the vault to `epoch` of the same key, the relayer's last send dropped.
fn next_epoch(server: &Server, epoch: u64) {
    let mut state = server.state.lock().unwrap();
    let signer = state.signer;
    state.epoch_signers.insert(epoch, signer);
    (state.epoch, state.known, state.pending_nonce) = (epoch, false, 7);
}

/// Has another relayer post `checkpoint`, which the vault finalizes, while the relayer's own send of it is dropped.
fn posted_elsewhere(server: &Server, checkpoint: &Checkpoint) {
    let mut state = server.state.lock().unwrap();
    (state.latest, state.finalized) = (Some(checkpoint.clone()), Some(checkpoint.clone()));
    let epoch = checkpoint.v3.as_ref().unwrap().epoch;
    state.accepted.insert(checkpoint.seq, (checkpoint.clone(), epoch));
    (state.known, state.pending_nonce) = (false, 7);
}
