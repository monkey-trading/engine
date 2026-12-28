//! An input proof from its fault to its reward: the checkpoints kept each poll, a paying proof committed only once its
//! checkpoint is kept and proven from a later block, its reward settled once due; a proof that pays nothing proven at
//! once; a proof that would revert set aside and taken again; a restart mid-proof; and a fault an earlier strike left
//! nothing to do.

use std::time::Duration;

use alloy::primitives::{B256, Bytes};
use alloy::sol_types::{SolCall, SolError};

use super::*;
use crate::test_support::capture_alerts_and_resolutions;
use crate::watch::inputs::abi::NotStale;

#[tokio::test(start_paused = true)]
async fn each_poll_keeps_its_new_postings_inside_their_window_once_in_one_transaction() {
    let chain = Fake::holding(&checkpoint(10, 7));
    let mut prover = prover(&dir("watch-inputs-keep"));
    let postings: BTreeSet<(u64, B256)> = [(10, B256::repeat_byte(1)), (11, B256::repeat_byte(2))].into();
    prover.keep_postings(&chain, &chain.now(), &postings, true).await.unwrap();
    prover.keep_postings(&chain, &chain.now(), &postings, true).await.unwrap();
    let mut more = postings.clone();
    more.insert((12, B256::repeat_byte(3)));
    prover.keep_postings(&chain, &chain.now(), &more, true).await.unwrap();
    // Past its challenge window, a checkpoint needs no keep: no strike refuses it.
    chain.state.lock().unwrap().past_window = Some(13);
    more.extend([(13, B256::repeat_byte(4)), (14, B256::repeat_byte(5))]);
    prover.keep_postings(&chain, &chain.now(), &more, true).await.unwrap();
    let keeps: Vec<Vec<u64>> =
        chain.sent().iter().map(|tx| keepCall::abi_decode(&tx.input).expect("a keep").seqs).collect();
    assert_eq!(keeps, [vec![10, 11], vec![12], vec![14]], "one keep a poll, of its new postings inside their window");
    assert!(chain.sent().iter().all(|tx| tx.to == INPUT_PROOF));
    assert!(chain.state.lock().unwrap().kept.contains(&(10, 2, checkpoint(10, 7).inputs)), "the held one is kept");
}

#[tokio::test(start_paused = true)]
async fn a_fault_that_pays_is_committed_once_kept_proven_from_a_later_block_and_its_reward_settled() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let held = checkpoint(10, 7);
    let chain = Fake::holding(&held);
    let fault = mismatch(&held);
    chain.faults.lock().unwrap().push(fault.clone());
    let mut prover = prover(&dir("watch-inputs-pays"));
    prover.consider_inputs(&chain, &chain.now(), vec![fault.clone()]).await.unwrap();
    prover.advance_inputs(&chain, &chain.now()).await.unwrap();
    let sent = chain.sent();
    assert_eq!(sent.len(), 1, "a keep of its checkpoint first, as none is kept: {sent:?}");
    assert_eq!(keepCall::abi_decode(&sent[0].input).unwrap().seqs, [10]);

    prover.advance_inputs(&chain, &chain.now()).await.unwrap();
    let sent = chain.sent();
    assert_eq!(sent.len(), 3, "then the commitment and the proof, in one poll: {sent:?}");
    let commitment = fault.commitment(RECIPIENT);
    assert_eq!(sent[1].input, Bytes::from(commitCall { commitment }.abi_encode()), "the commitment names no proof");
    assert_eq!(sent[2].input, Bytes::from(fault.call(RECIPIENT)));
    let paged = alerts.try_recv().expect("the landed proof pages");
    assert_eq!((paged["alert"].as_str(), paged["contract"].as_str()), ("watch_proof_submitted", "InputProof"));
    assert_eq!((paged["epoch"].as_str(), paged["seq"].as_str()), ("2", "10"));
    assert_eq!((paged["source"].as_str(), paged["kind"].as_str()), ("vault", "mismatch"));
    assert!(paged["message"].contains("claimed the epoch's reward"), "{paged:?}");
    let owed = prover.proofs.inputs[&2].reward.clone().expect("the reward is owed to the recipient");
    assert_eq!((owed.fault_proof, owed.recipient, owed.settles_at), (INPUT_PROOF, RECIPIENT, 1_000 + WINDOW_SECS));
    assert!(prover.proofs.inputs[&2].proof.is_none(), "a final proof is let go");

    *chain.time.lock().unwrap() = 1_000 + WINDOW_SECS;
    prover.advance_inputs(&chain, &chain.now()).await.unwrap();
    let settle = chain.sent().last().cloned().unwrap();
    assert_eq!(settle.input, Bytes::from(settleCall { epoch: 2 }.abi_encode()));
    prover.advance_inputs(&chain, &chain.now()).await.unwrap();
    assert!(prover.proofs.inputs[&2].reward.is_none(), "a paid reward is let go");
    assert!(prover.proofs.epochs.is_empty(), "no fault proof's state is touched");
}

#[tokio::test(start_paused = true)]
async fn a_fault_that_pays_nothing_is_proven_at_once_with_no_commitment() {
    let held = checkpoint(10, 0);
    let chain = Fake::holding(&held);
    let fault = mismatch(&held);
    chain.faults.lock().unwrap().push(fault.clone());
    let mut prover = prover(&dir("watch-inputs-no-turn"));
    prover.consider_inputs(&chain, &chain.now(), vec![fault.clone()]).await.unwrap();
    prover.advance_inputs(&chain, &chain.now()).await.unwrap();
    let sent = chain.sent();
    assert_eq!(sent.len(), 1, "the proof alone: {sent:?}");
    assert_eq!(sent[0].input, Bytes::from(fault.call(RECIPIENT)));
    assert!(chain.state.lock().unwrap().struck_epochs.contains(&2));
    assert!(prover.proofs.inputs[&2].reward.is_none() && prover.proofs.inputs[&2].proof.is_none());
}

#[tokio::test(start_paused = true)]
async fn a_proof_that_would_revert_is_set_aside_paged_and_taken_again_after_the_retry() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let held = checkpoint(10, 0);
    let chain = Fake::holding(&held);
    let fault = mismatch(&held);
    chain.faults.lock().unwrap().push(fault.clone());
    let revert = NotStale { source: 0, index: 4 }.abi_encode();
    *chain.reverts.lock().unwrap() = Some((fault.call(RECIPIENT).into(), revert.into()));
    let mut prover = prover(&dir("watch-inputs-reverts"));
    prover.consider_inputs(&chain, &chain.now(), vec![fault.clone()]).await.unwrap();
    prover.advance_inputs(&chain, &chain.now()).await.unwrap();
    assert!(chain.sent().is_empty(), "nothing is sent for a proof that would revert");
    let paged = alerts.try_recv().expect("the failure pages");
    assert_eq!((paged["alert"].as_str(), paged["contract"].as_str()), ("watch_proof_failed", "InputProof"));
    assert!(paged["message"].contains("NotStale(uint8,uint64)"), "{paged:?}");
    assert!(prover.proofs.inputs[&2].proof.is_none(), "set aside");

    prover.consider_inputs(&chain, &chain.now(), vec![fault.clone()]).await.unwrap();
    assert!(prover.proofs.inputs[&2].proof.is_none(), "not taken again within the retry");
    *chain.reverts.lock().unwrap() = None;
    tokio::time::advance(Duration::from_secs(31)).await;
    prover.consider_inputs(&chain, &chain.now(), vec![fault.clone()]).await.unwrap();
    prover.advance_inputs(&chain, &chain.now()).await.unwrap();
    assert_eq!(chain.sent().len(), 1, "taken again once the retry has passed, and proven");
    let ended = resolved.try_recv().expect("the episode ends");
    assert_eq!((ended["alert_resolved"].as_str(), ended["contract"].as_str()), ("watch_proof_failed", "InputProof"));
}

#[tokio::test(start_paused = true)]
async fn a_restart_mid_proof_resumes_from_the_stage_it_kept_and_sends_nothing_twice() {
    let held = checkpoint(10, 7);
    let chain = Fake::holding(&held);
    let fault = mismatch(&held);
    chain.faults.lock().unwrap().push(fault.clone());
    let dir = dir("watch-inputs-restart");
    let mut first = prover(&dir);
    let postings: BTreeSet<(u64, B256)> = [(10, held.root)].into();
    first.keep_postings(&chain, &chain.now(), &postings, true).await.unwrap();
    *chain.lands.lock().unwrap() = false;
    first.consider_inputs(&chain, &chain.now(), vec![fault.clone()]).await.unwrap();
    first.advance_inputs(&chain, &chain.now()).await.unwrap();
    assert_eq!(chain.sent().len(), 2, "the keep, then the commitment, which has not landed");
    drop(first);

    let mut second = prover(&dir);
    chain.land_all();
    *chain.lands.lock().unwrap() = true;
    second.consider_inputs(&chain, &chain.now(), vec![fault.clone()]).await.unwrap();
    second.advance_inputs(&chain, &chain.now()).await.unwrap();
    let sent = chain.sent();
    let commits = sent.iter().filter(|tx| commitCall::abi_decode(&tx.input).is_ok()).count();
    assert_eq!(commits, 1, "the commitment kept is found on the chain, not sent again");
    assert_eq!(sent.last().unwrap().input, Bytes::from(fault.call(RECIPIENT)), "and the proof follows it");
    assert!(second.proofs.inputs[&2].reward.is_some(), "its reward claimed");
}

#[tokio::test(start_paused = true)]
async fn a_fault_whose_checkpoint_an_earlier_strike_refused_is_left_when_its_proof_pays_nothing() {
    let held = checkpoint(10, 0);
    let chain = Fake::default();
    let mut prover = prover(&dir("watch-inputs-earlier"));
    prover.consider_inputs(&chain, &chain.now(), vec![mismatch(&held)]).await.unwrap();
    prover.advance_inputs(&chain, &chain.now()).await.unwrap();
    assert!(chain.sent().is_empty(), "the vault no longer holds it, and its proof would pay nothing");
    assert!(prover.proofs.inputs[&2].proof.is_none());
    assert!(prover.proofs.inputs[&2].tried.contains(&mismatch(&held).id()), "passed over for good");
}
