//! An input proof through what can go wrong: no agreed gas estimate, a strike that refuses its checkpoint before it is
//! kept, a reorganisation that undoes its strike before it is final, a strike that claims nothing though its commitment
//! is on the chain, and a transaction behind a nonce a reorganisation emptied.

use std::time::Duration;

use alloy::primitives::{B256, Bytes};

use super::*;
use crate::test_support::capture_alerts_and_resolutions;
use crate::watch::prove::inputs::PROVE_LEAST;
use crate::watch::prove::state::Stage;
use crate::watch::prove::{PROMOTION_GAS, STUCK_AFTER};

/// The input proof under way of epoch 2.
fn stage(prover: &Prover) -> Option<Stage> {
    prover.proofs.inputs.get(&2).and_then(|held| held.proof.as_ref()).map(|proof| proof.stage.clone())
}

/// The transactions sent that are `fault`'s proof.
fn proofs(chain: &Fake, fault: &InputFault) -> Vec<Taken> {
    let call = Bytes::from(fault.call(RECIPIENT));
    chain.sent().into_iter().filter(|tx| tx.input == call).collect()
}

#[tokio::test(start_paused = true)]
async fn a_proof_with_no_agreed_gas_estimate_is_signed_with_room_for_the_promotion() {
    let held = checkpoint(10, 0);
    let chain = Fake::holding(&held);
    let fault = mismatch(&held);
    chain.faults.lock().unwrap().push(fault.clone());
    *chain.estimates.lock().unwrap() = false;
    let mut prover = prover(&dir("watch-inputs-no-estimate"));
    prover.consider_inputs(&chain, &chain.now(), vec![fault.clone()]).await.unwrap();
    prover.advance_inputs(&chain, &chain.now()).await.unwrap();
    let sent = proofs(&chain, &fault);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(
        sent[0].gas, PROVE_LEAST,
        "the floor, which a strike that pauses the vault keeps its promotion's gas in"
    );
    assert!(sent[0].gas > PROMOTION_GAS);
    assert!(chain.state.lock().unwrap().struck_epochs.contains(&2));
}

#[tokio::test(start_paused = true)]
async fn a_paying_proof_whose_checkpoint_a_strike_refused_before_it_was_kept_is_let_go() {
    let (_guard, _alerts, mut resolved) = capture_alerts_and_resolutions();
    let held = checkpoint(10, 7);
    let chain = Fake::holding(&held);
    let fault = mismatch(&held);
    chain.faults.lock().unwrap().push(fault.clone());
    *chain.lands.lock().unwrap() = false;
    let mut prover = prover(&dir("watch-inputs-unkept"));
    prover.consider_inputs(&chain, &chain.now(), vec![fault.clone()]).await.unwrap();
    prover.advance_inputs(&chain, &chain.now()).await.unwrap();
    assert_eq!(chain.sent().len(), 1, "a keep of its checkpoint, which has not landed");

    // Another prover strikes the epoch through another checkpoint first: the vault no longer holds this one, and the
    // keep, once it lands, keeps nothing.
    {
        let mut state = chain.state.lock().unwrap();
        state.held.remove(&held.seq);
        state.struck_epochs.insert(held.epoch);
    }
    chain.land_all();
    *chain.lands.lock().unwrap() = true;
    prover.advance_inputs(&chain, &chain.now()).await.unwrap();
    assert!(stage(&prover).is_none(), "the proof is let go");
    assert!(prover.proofs.inputs[&2].tried.contains(&fault.id()), "its fault passed over for good");
    let ended = resolved.try_recv().expect("any failure the proof paged ends");
    assert_eq!((ended["alert_resolved"].as_str(), ended["contract"].as_str()), ("watch_proof_failed", "InputProof"));

    tokio::time::advance(Duration::from_secs(31)).await;
    prover.consider_inputs(&chain, &chain.now(), vec![fault.clone()]).await.unwrap();
    prover.advance_inputs(&chain, &chain.now()).await.unwrap();
    assert_eq!(chain.sent().len(), 1, "no keep is sent again, and no proof");
}

#[tokio::test(start_paused = true)]
async fn a_landed_proof_the_finalized_chain_lacks_is_sent_again() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let held = checkpoint(10, 0);
    let chain = Fake::holding(&held);
    let fault = mismatch(&held);
    chain.faults.lock().unwrap().push(fault.clone());
    *chain.trailing.lock().unwrap() = 10;
    let mut prover = prover(&dir("watch-inputs-reorganised"));
    prover.consider_inputs(&chain, &chain.now(), vec![fault.clone()]).await.unwrap();
    prover.advance_inputs(&chain, &chain.now()).await.unwrap();
    assert!(matches!(stage(&prover), Some(Stage::Landed { .. })), "held until its block is final");
    let landed = alerts.try_recv().expect("the landed proof pages");
    assert_eq!(landed["alert"], "watch_proof_submitted");

    // A reorganisation undoes the strike before its block is final.
    {
        let mut state = chain.state.lock().unwrap();
        state.held.insert(held.seq, stored(&held));
        state.struck_epochs.remove(&held.epoch);
    }
    *chain.trailing.lock().unwrap() = 0;
    prover.advance_inputs(&chain, &chain.now()).await.unwrap();
    assert_eq!(stage(&prover), Some(Stage::Committed), "to be sent again");
    let failed = alerts.try_recv().expect("the undone proof pages");
    assert_eq!((failed["alert"].as_str(), failed["contract"].as_str()), ("watch_proof_failed", "InputProof"));
    assert!(failed["message"].contains("not on the finalized chain"), "{failed:?}");

    tokio::time::advance(Duration::from_secs(31)).await;
    prover.advance_inputs(&chain, &chain.now()).await.unwrap();
    assert_eq!(proofs(&chain, &fault).len(), 2, "sent again once the retry has passed");
    assert!(chain.state.lock().unwrap().struck_epochs.contains(&2), "and struck on the chain that stays");
    assert!(stage(&prover).is_none(), "final, the proof is let go");
}

#[tokio::test(start_paused = true)]
async fn a_paying_proof_that_claimed_nothing_is_sent_once_more_and_a_restart_pages_it_again() {
    let held = checkpoint(10, 7);
    let chain = Fake::holding(&held);
    let fault = mismatch(&held);
    chain.faults.lock().unwrap().push(fault.clone());
    *chain.rewards.lock().unwrap() = false;
    let dir = dir("watch-inputs-restruck");
    let mut first = prover(&dir);
    first.consider_inputs(&chain, &chain.now(), vec![fault.clone()]).await.unwrap();
    first.advance_inputs(&chain, &chain.now()).await.unwrap();
    first.advance_inputs(&chain, &chain.now()).await.unwrap();
    assert_eq!(proofs(&chain, &fault).len(), 1, "the proof goes once, after its keep and its commitment");
    let proof = first.proofs.inputs[&2].proof.clone().expect("the proof is held");
    assert_eq!(proof.stage, Stage::Committed, "to be sent once more, from a later block");
    let restruck = proof.restruck.expect("its first landing is noted");
    drop(first);

    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let mut second = prover(&dir);
    let again = alerts.try_recv().expect("a restart pages the proof again");
    assert_eq!((again["alert"].as_str(), again["contract"].as_str()), ("watch_proof_submitted", "InputProof"));
    assert_eq!(again["transaction"], restruck.to_string().as_str());

    second.advance_inputs(&chain, &chain.now()).await.unwrap();
    assert_eq!(proofs(&chain, &fault).len(), 2, "sent once more");
    second.advance_inputs(&chain, &chain.now()).await.unwrap();
    assert_eq!(proofs(&chain, &fault).len(), 2, "and no more, though it claimed nothing again");
    assert!(stage(&second).is_none(), "final, the proof is let go");
    assert!(second.proofs.inputs[&2].reward.is_none());
}

#[tokio::test(start_paused = true)]
async fn a_proof_behind_a_nonce_a_reorganisation_emptied_is_signed_again_and_fills_it() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let held = checkpoint(10, 0);
    let chain = Fake::holding(&held);
    let fault = mismatch(&held);
    chain.faults.lock().unwrap().push(fault.clone());
    let mut prover = prover(&dir("watch-inputs-blocked"));
    // A keep lands at nonce 0, and its orphan is let go once that nonce is used.
    let postings: BTreeSet<(u64, B256)> = [(held.seq, held.root)].into();
    prover.keep_postings(&chain, &chain.now(), &postings, true).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert!(prover.proofs.orphans.is_empty());

    // The proof goes at nonce 1 and does not land; a reorganisation then undoes the keep.
    *chain.lands.lock().unwrap() = false;
    prover.consider_inputs(&chain, &chain.now(), vec![fault.clone()]).await.unwrap();
    prover.advance_inputs(&chain, &chain.now()).await.unwrap();
    assert_eq!(proofs(&chain, &fault)[0].nonce, 1);
    chain.state.lock().unwrap().landed.remove(0);

    tokio::time::advance(STUCK_AFTER + Duration::from_secs(1)).await;
    prover.advance_inputs(&chain, &chain.now()).await.unwrap();
    assert_eq!(stage(&prover), Some(Stage::Planned), "taken again from the stage the chain shows");
    let failed = alerts.try_recv().expect("the blocked proof pages");
    assert_eq!((failed["alert"].as_str(), failed["contract"].as_str()), ("watch_proof_failed", "InputProof"));
    assert!(failed["message"].contains("waited behind nonce"), "{failed:?}");
    assert!(prover.proofs.orphans.iter().any(|sent| sent.nonce == 1), "the blocked transaction stays an orphan");

    *chain.lands.lock().unwrap() = true;
    tokio::time::advance(Duration::from_secs(31)).await;
    prover.advance_inputs(&chain, &chain.now()).await.unwrap();
    let sent = proofs(&chain, &fault);
    assert_eq!(sent.last().map(|tx| tx.nonce), Some(0), "signed again at the emptied nonce");
    assert!(chain.state.lock().unwrap().struck_epochs.contains(&2));
}
