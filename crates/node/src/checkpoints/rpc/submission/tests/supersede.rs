//! A checkpoint the vault refuses for good: superseded in its reservation, never sent again, across a restart too,
//! and its nonce taken by the next checkpoint over its parent, whether the refused one was never sent or its own
//! send reverted, and whichever call that may consume the nonce, its own, its reuse provenance's or a superseded
//! one's, does.

use super::*;
use crate::checkpoints::Superseded;
use crate::checkpoints::rpc::submission::tests::fakes::{CHAIN_TIME, STAMP_TOLERANCE};

/// A checkpoint stamped past the store's tolerance of block time is superseded before anything is sent: a repost and a
/// restart's post send nothing, a checkpoint over another parent takes nothing, and the next one over its parent takes
/// its nonce.
#[tokio::test]
async fn a_stale_checkpoint_is_superseded_before_a_send_and_its_nonce_goes_to_the_next() {
    let dir = scratch_dir("submission-superseded-queued");
    fs::create_dir_all(&dir).unwrap();
    let server = Server::start(&dir).await;
    let chain = rpc(&server.url, &dir);
    let stale = signed(10, CheckpointParent::default(), (CHAIN_TIME - STAMP_TOLERANCE - 1) * 1000, 1);
    let error = chain.post(&stale).await.unwrap_err();
    assert!(error.is::<Superseded>(), "{error:#}");
    assert!(server.state.lock().unwrap().sent.is_empty(), "nothing is sent");
    let record = read_record(&dir);
    assert_eq!((record["superseded"].clone(), record["nonce"].clone()), (json!(true), json!(7)));
    assert!(chain.post(&stale).await.unwrap_err().is::<Superseded>(), "a repost");
    let restarted = rpc(&server.url, &dir);
    assert!(restarted.post(&stale).await.unwrap_err().is::<Superseded>(), "a restart's post");
    assert!(server.state.lock().unwrap().sent.is_empty());
    // No live work a restart's log must hold: a checkpoint over its parent may follow it there.
    assert_eq!(crate::checkpoints::CheckpointChain::reserved_checkpoint(&restarted).unwrap(), None);

    let elsewhere = nonce_progress::successor(&checkpoint(9), 12);
    assert!(restarted.post(&elsewhere).await.is_err(), "a checkpoint over another parent");
    let next = checkpoint(11);
    restarted.post(&next).await.unwrap();
    let sent = server.state.lock().unwrap().sent.clone();
    assert_eq!((sent.len(), sent[0]["nonce"].as_str()), (1, Some("0x7")));
    let record = read_record(&dir);
    assert_eq!(record["checkpoint"], serde_json::to_value(&next).unwrap());
    assert!(record.get("superseded").is_none(), "the next reservation is live");
}

/// The store's interval cap, production's.
pub(super) const MAX_INTERVAL: u64 = 1 << 20;

/// The store takes a checkpoint covering exactly its interval cap however old its stamp, so a stale link of a backlog's
/// chain is sent, never superseded, while one a command short of the cap is superseded. A store with no cap, whose
/// `maxInterval` reverts, takes no stale checkpoint, the link included.
#[tokio::test]
async fn a_stale_checkpoint_of_a_full_interval_is_sent_not_superseded() {
    let dir = scratch_dir("submission-superseded-interval");
    fs::create_dir_all(&dir).unwrap();
    let server = Server::start(&dir).await;
    let chain = rpc(&server.url, &dir).with_max_interval(Some(MAX_INTERVAL));
    let stale = (CHAIN_TIME - STAMP_TOLERANCE - 1) * 1000;
    // With no parent, a checkpoint covers the commands from seq zero on.
    let short = signed(MAX_INTERVAL - 2, CheckpointParent::default(), stale, 1);
    assert!(chain.post(&short).await.unwrap_err().is::<Superseded>(), "a command short of the cap");
    let link = signed(MAX_INTERVAL - 1, CheckpointParent::default(), stale, 1);
    chain.post(&link).await.unwrap();
    let sent = server.state.lock().unwrap().sent.clone();
    assert_eq!((sent.len(), sent[0]["nonce"].as_str()), (1, Some("0x7")), "the link takes the superseded one's nonce");
    assert!(read_record(&dir).get("superseded").is_none(), "the link's reservation is live");

    let dir = scratch_dir("submission-superseded-uncapped");
    fs::create_dir_all(&dir).unwrap();
    let server = Server::start(&dir).await;
    let uncapped = rpc(&server.url, &dir).with_max_interval(None);
    assert!(uncapped.post(&link).await.unwrap_err().is::<Superseded>(), "a store with no cap");
    assert!(server.state.lock().unwrap().sent.is_empty());
}

/// A checkpoint past the cap from its parent, which an older release reserved and the store refused, holds its nonce
/// for the first link the gate rebuilt over that parent, at an earlier seq: the store refuses the one past the cap for
/// good.
#[tokio::test]
async fn a_checkpoint_past_the_cap_passes_its_nonce_to_the_first_rebuilt_link() {
    let dir = scratch_dir("submission-past-cap");
    fs::create_dir_all(&dir).unwrap();
    let server = Server::start(&dir).await;
    let fresh = CHAIN_TIME * 1000;
    let past = signed(MAX_INTERVAL + 5, CheckpointParent::default(), fresh, 1);
    server.state.lock().unwrap().reject_send = true;
    assert!(rpc(&server.url, &dir).with_max_interval(None).post(&past).await.is_err(), "the store refuses it");
    server.state.lock().unwrap().reject_send = false;
    let upgraded = rpc(&server.url, &dir).with_max_interval(Some(MAX_INTERVAL));
    let link = signed(MAX_INTERVAL - 1, CheckpointParent::default(), fresh, 1);
    upgraded.post(&link).await.unwrap();
    let sent = server.state.lock().unwrap().sent.clone();
    assert_eq!(sent.last().unwrap()["nonce"].as_str(), Some("0x7"), "on the nonce the checkpoint past the cap held");
    assert_eq!(read_record(&dir)["checkpoint"], serde_json::to_value(&link).unwrap());
}

/// A link superseded for its past signer epoch passes its nonce to the same link signed again in the vault's epoch,
/// and a checkpoint past the cap passes it to a link over a later link another relayer posted.
#[tokio::test]
async fn a_link_signed_again_or_over_a_later_link_takes_a_refused_ones_nonce() {
    let dir = scratch_dir("submission-signed-again");
    fs::create_dir_all(&dir).unwrap();
    let server = Server::start(&dir).await;
    {
        let mut state = server.state.lock().unwrap();
        state.epoch = 2;
        let signer = state.signer;
        state.epoch_signers.insert(2, signer);
    }
    let chain = rpc(&server.url, &dir).with_max_interval(Some(MAX_INTERVAL));
    let fresh = CHAIN_TIME * 1000;
    let past_epoch = signed(MAX_INTERVAL - 1, CheckpointParent::default(), fresh, 1);
    assert!(chain.post(&past_epoch).await.unwrap_err().is::<Superseded>(), "its epoch is past");
    let again = signed(MAX_INTERVAL - 1, CheckpointParent::default(), fresh, 2);
    chain.post(&again).await.unwrap();
    let sent = server.state.lock().unwrap().sent.clone();
    assert_eq!(sent.last().unwrap()["nonce"].as_str(), Some("0x7"), "the link signed again takes the nonce");

    let dir = scratch_dir("submission-past-cap-later-parent");
    fs::create_dir_all(&dir).unwrap();
    let server = Server::start(&dir).await;
    let past = signed(MAX_INTERVAL + 5, CheckpointParent::default(), fresh, 1);
    server.state.lock().unwrap().reject_send = true;
    assert!(rpc(&server.url, &dir).with_max_interval(None).post(&past).await.is_err(), "the store refuses it");
    let first = signed(MAX_INTERVAL - 1, CheckpointParent::default(), fresh, 1);
    {
        let mut state = server.state.lock().unwrap();
        state.reject_send = false;
        // Another relayer posted the first link, which the vault holds as its latest.
        (state.latest, state.finalized) = (Some(first.clone()), Some(first.clone()));
    }
    let parent = CheckpointParent { has_checkpoint: true, seq: first.seq, root: first.root.parse().unwrap() };
    let second = signed(2 * MAX_INTERVAL - 1, parent, fresh, 1);
    rpc(&server.url, &dir).with_max_interval(Some(MAX_INTERVAL)).post(&second).await.unwrap();
    let sent = server.state.lock().unwrap().sent.clone();
    assert_eq!(sent.last().unwrap()["nonce"].as_str(), Some("0x7"), "the link over the later link takes the nonce");
}

/// A link superseded for its past epoch after a send whose answer was lost hands its nonce to the link signed again.
/// Another relayer posts that link, and the first send then lands and consumes the nonce, reverting. The checkpoint
/// over the link takes the next nonce.
#[tokio::test]
async fn a_superseded_send_that_lands_after_its_link_was_posted_moves_the_next_checkpoint_on() {
    let dir = scratch_dir("submission-signed-again-resurfaced");
    fs::create_dir_all(&dir).unwrap();
    let server = Server::start(&dir).await;
    let chain = rpc(&server.url, &dir).with_max_interval(Some(MAX_INTERVAL));
    let fresh = CHAIN_TIME * 1000;
    let first = signed(MAX_INTERVAL - 1, CheckpointParent::default(), fresh, 1);
    server.state.lock().unwrap().lose_response = true;
    assert!(chain.post(&first).await.is_err(), "the send's answer is lost");
    {
        // The vault moved to a new epoch of the same key, and the send was dropped.
        let mut state = server.state.lock().unwrap();
        let signer = state.signer;
        state.epoch_signers.insert(2, signer);
        (state.epoch, state.known, state.pending_nonce) = (2, false, 7);
    }
    assert!(chain.post(&first).await.unwrap_err().is::<Superseded>(), "its epoch is past");
    let again = signed(MAX_INTERVAL - 1, CheckpointParent::default(), fresh, 2);
    chain.post(&again).await.unwrap();
    assert_eq!(read_record(&dir)["superseded_calls"].as_array().map(Vec::len), Some(1), "it keeps the sent call");
    {
        // Another relayer posted the link signed again, and then the first send landed, reverting.
        let mut state = server.state.lock().unwrap();
        (state.latest, state.finalized) = (Some(again.clone()), Some(again.clone()));
        state.accepted.insert(again.seq, (again.clone(), 2));
        (state.consumer, state.latest_nonce, state.pending_nonce) = (Some(state.sent[0].clone()), 8, 8);
    }
    let parent = CheckpointParent { has_checkpoint: true, seq: again.seq, root: again.root.parse().unwrap() };
    chain.post(&signed(2 * MAX_INTERVAL - 1, parent, fresh, 2)).await.unwrap();
    let sent = server.state.lock().unwrap().sent.clone();
    assert_eq!(sent.last().unwrap()["nonce"].as_str(), Some("0x8"), "the checkpoint over the link takes the next");
}

/// A retried post that finds its reservation already marked superseded makes the mark durable before it releases the
/// work: a reservation that cannot be synced is an error, not `Superseded`, and nothing is released until it can.
#[tokio::test]
async fn a_retried_post_syncs_a_superseded_mark_before_it_releases_the_checkpoint() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch_dir("submission-superseded-sync");
    fs::create_dir_all(&dir).unwrap();
    let server = Server::start(&dir).await;
    let chain = rpc(&server.url, &dir);
    let stale = signed(10, CheckpointParent::default(), (CHAIN_TIME - STAMP_TOLERANCE - 1) * 1000, 1);
    assert!(chain.post(&stale).await.unwrap_err().is::<Superseded>());
    let record = dir.join("checkpoint-submission.json");
    // A record whose file cannot be opened for its sync stands for one whose sync fails.
    fs::set_permissions(&record, fs::Permissions::from_mode(0o444)).unwrap();
    let error = chain.post(&stale).await.unwrap_err();
    assert!(!error.is::<Superseded>(), "{error:#}");
    assert!(format!("{error:#}").contains("for sync"), "{error:#}");
    fs::set_permissions(&record, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(chain.post(&stale).await.unwrap_err().is::<Superseded>(), "released once it is durable");
    assert!(server.state.lock().unwrap().sent.is_empty());
}

/// A reservation keeps every call that may still consume its nonce: past the bound the nonce goes to no further
/// checkpoint, nothing more is sent, and the newest refused one stays reserved with all the calls before it.
#[tokio::test]
async fn a_nonce_holding_the_most_superseded_calls_is_handed_to_no_further_checkpoint() {
    let dir = scratch_dir("submission-superseded-bound");
    fs::create_dir_all(&dir).unwrap();
    let server = Server::start(&dir).await;
    let chain = rpc(&server.url, &dir);
    for seq in 10..=26 {
        // Sent, dropped from the pool, and refused once block time passes its stamp.
        chain.post(&checkpoint(seq)).await.unwrap();
        {
            let mut state = server.state.lock().unwrap();
            (state.known, state.time) = (false, CHAIN_TIME + STAMP_TOLERANCE + 1);
            // The send was dropped from the pool, so the relayer has nothing pending.
            state.pending_nonce = state.latest_nonce;
        }
        assert!(chain.post(&checkpoint(seq)).await.unwrap_err().is::<Superseded>(), "checkpoint {seq}");
        let mut state = server.state.lock().unwrap();
        (state.known, state.time) = (true, CHAIN_TIME);
    }
    let sent = server.state.lock().unwrap().sent.len();
    let record = read_record(&dir);
    assert_eq!(record["checkpoint"]["seq"], json!(26));
    assert_eq!(record["superseded_calls"].as_array().map(Vec::len), Some(16));
    let error = chain.post(&checkpoint(27)).await.unwrap_err();
    assert!(
        !error.is::<Superseded>() && format!("{error:#}").contains("already holds 16 superseded calls"),
        "{error:#}"
    );
    assert_eq!(read_record(&dir), record, "the reservation is unchanged");
    assert_eq!(server.state.lock().unwrap().sent.len(), sent, "nothing more is sent");
}

/// A checkpoint superseded before any send was attempted cannot consume its nonce, so it adds no call and an
/// outage that supersedes many of them never fills the bound; one whose send the endpoint refused outright adds none
/// either.
#[tokio::test]
async fn checkpoints_never_sent_add_no_superseded_call() {
    let dir = scratch_dir("submission-superseded-unsent");
    fs::create_dir_all(&dir).unwrap();
    let server = Server::start(&dir).await;
    let chain = rpc(&server.url, &dir);
    let stale = |seq| signed(seq, CheckpointParent::default(), (CHAIN_TIME - STAMP_TOLERANCE - 1) * 1000, 1);
    for seq in 10..40 {
        assert!(chain.post(&stale(seq)).await.unwrap_err().is::<Superseded>(), "checkpoint {seq}");
    }
    assert!(read_record(&dir).get("superseded_calls").is_none(), "no call was ever sent");
    // An endpoint that answers the send with an error took nothing: the attempt is cleared, the retry sends.
    server.state.lock().unwrap().reject_send = true;
    assert!(chain.post(&checkpoint(40)).await.is_err());
    assert!(read_record(&dir).get("send_attempted").is_none(), "the refused send is not an attempt");
    // A later refused send does not erase an earlier one that may have been broadcast.
    let path = dir.join("checkpoint-submission.json");
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["send_attempted"] = json!(true);
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    assert!(chain.post(&checkpoint(40)).await.is_err());
    assert_eq!(read_record(&dir)["send_attempted"], json!(true), "the earlier send may have been broadcast");
    server.state.lock().unwrap().reject_send = false;
    chain.post(&checkpoint(40)).await.unwrap();
}

/// A checkpoint whose own send reverted once block time passed its stamp is superseded at the next nonce, which the
/// next checkpoint over its parent takes; one stamped within the tolerance is posted, not superseded.
#[tokio::test]
async fn a_checkpoint_whose_send_reverted_stale_is_superseded_at_the_next_nonce() {
    let dir = scratch_dir("submission-superseded-sent");
    fs::create_dir_all(&dir).unwrap();
    let server = Server::start(&dir).await;
    let chain = rpc(&server.url, &dir);
    let sent = checkpoint(10);
    chain.post(&sent).await.unwrap();
    let own = server.state.lock().unwrap().sent[0].clone();
    {
        // The send was mined after block time passed the stamp by more than the tolerance, and reverted.
        let mut state = server.state.lock().unwrap();
        state.latest_nonce = 8;
        state.pending_nonce = 8;
        state.consumer = Some(own);
        state.time = CHAIN_TIME + STAMP_TOLERANCE + 1;
    }
    let error = chain.post(&sent).await.unwrap_err();
    assert!(error.is::<Superseded>(), "{error:#}");
    let record = read_record(&dir);
    assert_eq!((record["superseded"].clone(), record["nonce"].clone()), (json!(true), json!(8)));
    assert_eq!(server.state.lock().unwrap().sent.len(), 1, "nothing more is sent");

    let next = signed(11, CheckpointParent::default(), (CHAIN_TIME + STAMP_TOLERANCE + 1) * 1000, 1);
    chain.post(&next).await.unwrap();
    let sent = server.state.lock().unwrap().sent.clone();
    assert_eq!((sent.len(), sent[1]["nonce"].as_str()), (2, Some("0x8")));
}

/// A checkpoint signed under an epoch the vault has moved past is superseded too: no later block takes it.
#[tokio::test]
async fn a_checkpoint_of_a_past_epoch_is_superseded() {
    let dir = scratch_dir("submission-superseded-epoch");
    fs::create_dir_all(&dir).unwrap();
    let server = Server::start(&dir).await;
    server.state.lock().unwrap().epoch = 2;
    let chain = rpc(&server.url, &dir);
    let error = chain.post(&checkpoint(10)).await.unwrap_err();
    assert!(error.is::<Superseded>(), "{error:#}");
    assert!(server.state.lock().unwrap().sent.is_empty());
}

/// A checkpoint that reused a finalized predecessor's free nonce and was then superseded keeps that provenance: when the
/// predecessor's dropped send resurfaces and consumes the nonce, the next checkpoint over the same parent takes the next.
#[tokio::test]
async fn a_superseded_reuse_moves_on_when_its_predecessors_send_consumes_the_nonce() {
    let dir = scratch_dir("submission-superseded-reused");
    fs::create_dir_all(&dir).unwrap();
    let server = Server::start(&dir).await;
    let chain = rpc(&server.url, &dir);
    let first = checkpoint(10);
    chain.post(&first).await.unwrap();
    {
        // A relay finalized the first checkpoint and the node's own send was dropped.
        let mut state = server.state.lock().unwrap();
        (state.latest, state.finalized, state.known, state.pending_nonce) =
            (Some(first.clone()), Some(first.clone()), false, 7);
        state.accepted.insert(first.seq, (first.clone(), 1));
    }
    let over = CheckpointParent { has_checkpoint: true, seq: first.seq, root: first.root.parse().unwrap() };
    let stale = signed(11, over, (CHAIN_TIME - STAMP_TOLERANCE - 1) * 1000, 1);
    assert!(chain.post(&stale).await.unwrap_err().is::<Superseded>());
    assert_eq!(read_record(&dir)["reused_through"], serde_json::to_value(&first).unwrap());
    {
        let mut state = server.state.lock().unwrap();
        (state.consumer, state.latest_nonce, state.pending_nonce) = (Some(state.sent[0].clone()), 8, 8);
    }
    chain.post(&signed(12, over, CHAIN_TIME * 1000, 1)).await.unwrap();
    let sent = server.state.lock().unwrap().sent.clone();
    assert_eq!((sent.len(), sent[1]["nonce"].as_str()), (2, Some("0x8")), "the next takes the next nonce");
}

/// A checkpoint superseded after a send whose answer was lost, so no hash was saved, and which the endpoint dropped,
/// hands its nonce on with its own call: when that send resurfaces and consumes the nonce, reverting, the checkpoint
/// holding it moves to the next nonce.
#[tokio::test]
async fn a_superseded_send_that_resurfaces_moves_the_holder_of_its_nonce_on() {
    let dir = scratch_dir("submission-superseded-resurfaced");
    fs::create_dir_all(&dir).unwrap();
    let server = Server::start(&dir).await;
    let chain = rpc(&server.url, &dir);
    let sent = checkpoint(10);
    server.state.lock().unwrap().lose_response = true;
    assert!(chain.post(&sent).await.is_err(), "the send's answer is lost");
    assert!(read_record(&dir).get("transaction_hash").is_none_or(Value::is_null), "no hash is saved");
    {
        // Block time passed the stamp and the send was dropped.
        let mut state = server.state.lock().unwrap();
        (state.time, state.known, state.pending_nonce) = (CHAIN_TIME + STAMP_TOLERANCE + 1, false, 7);
    }
    assert!(chain.post(&sent).await.unwrap_err().is::<Superseded>());
    let next = signed(11, CheckpointParent::default(), (CHAIN_TIME + STAMP_TOLERANCE + 1) * 1000, 1);
    chain.post(&next).await.unwrap();
    assert_eq!(read_record(&dir)["superseded_calls"].as_array().map(Vec::len), Some(1), "it keeps the sent call");
    {
        let mut state = server.state.lock().unwrap();
        (state.consumer, state.latest_nonce, state.pending_nonce) = (Some(state.sent[0].clone()), 8, 8);
    }
    chain.post(&next).await.unwrap();
    let sends = server.state.lock().unwrap().sent.clone();
    assert_eq!(sends.iter().map(|tx| tx["nonce"].as_str().unwrap()).collect::<Vec<_>>(), ["0x7", "0x7", "0x8"]);
}

// ── Helpers ──

/// The test key's v3 checkpoint at `seq` over `parent`, with root 0x22.., stamped `stamp` under `epoch`.
pub(super) fn signed(seq: u64, parent: CheckpointParent, stamp: u64, epoch: u64) -> Checkpoint {
    let key = EnclaveKey::test_key();
    let v3 = crate::log::CheckpointV3 { stamp, epoch, ..v3() };
    let root = [0x22; 32];
    let (signature, pq_signature) = key.sign_checkpoint_v3(domain(), seq, &root, parent, &v3).unwrap().fields();
    Checkpoint {
        parent: Some(parent),
        seq,
        root: format!("0x{}", hex::encode(root)),
        signature,
        signer: key.address_hex(),
        domain: Some(domain()),
        pq_signature,
        deferred_withdrawals: true,
        v3: Some(v3),
    }
}
