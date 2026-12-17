//! A checkpoint the vault refuses for good: superseded in its reservation, never sent again, across a restart too,
//! and its nonce taken by the next checkpoint over its parent, whether the refused one was never sent or its own
//! send reverted.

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

// ── Helpers ──

/// The test key's v3 checkpoint at `seq` over `parent`, with root 0x22.., stamped `stamp` under `epoch`.
fn signed(seq: u64, parent: CheckpointParent, stamp: u64, epoch: u64) -> Checkpoint {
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
