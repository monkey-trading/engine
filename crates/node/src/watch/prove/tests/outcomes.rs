//! What decides a kept transaction's fate: voted state at an agreed block whose mined nonce shows its nonce used, never
//! one provider's receipt; a nonce below it that no transaction holds lets nothing go until it has waited too long,
//! when the nonce is filled; a landed strike is kept until its block is final, and committed and struck again when a
//! reorganisation undid it; and a reward is kept until a final block shows it paid.

use std::time::Duration;

use alloy::sol_types::SolError;

use super::*;
use crate::test_support::capture_alerts_and_resolutions;

/// A receipt as a lying provider shows it, with `status` and no events.
fn forged(status: u64) -> Receipt {
    Receipt { status: Some(U64::from(status)), logs: Vec::new(), block_number: None }
}

#[tokio::test(start_paused = true)]
async fn a_receipt_one_provider_forged_for_a_commitment_neither_strikes_nor_stops_the_resending() {
    let chain = Fake::default();
    *chain.lands.lock().unwrap() = false;
    let mut prover = prover(&scratch_dir("watch-prove-forged-commit"));
    prover.consider(&chain, &chain.now(), (2, 10), &[checkpoint(2, 10, 9), head(2, 10, 1)]).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    let commit = chain.sent()[0].clone();
    chain.forged_receipts.lock().unwrap().insert(commit.hash, forged(1));
    tokio::time::advance(RESEND_AFTER).await;
    prover.advance(&chain, &chain.now()).await.unwrap();
    let sent = chain.sent();
    assert!(sent.iter().all(|tx| tx.hash == commit.hash), "no strike follows a receipt nothing on the chain backs");
    assert_eq!(sent.len(), 2, "the kept commitment is sent again");
    assert!(matches!(prover.proofs.epochs[&2].proof.as_ref().unwrap().stage, Stage::Committing { .. }));
}

#[tokio::test(start_paused = true)]
async fn a_strike_that_struck_and_claimed_keeps_its_reward_whatever_a_provider_says_of_its_status() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let chain = Fake::default();
    // A lying provider reports every transaction the watcher sends as reverted.
    *chain.misreports.lock().unwrap() = true;
    let mut prover = prover(&scratch_dir("watch-prove-forged-revert"));
    let (forged_checkpoint, head) = (checkpoint(2, 10, 9), head(2, 10, 1));
    prover.consider(&chain, &chain.now(), (2, 10), &[forged_checkpoint.clone(), head.clone()]).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    let strike = Bytes::from(artefact::strike_call(&forged_checkpoint, &head, RECIPIENT));
    assert!(chain.sent().iter().any(|tx| tx.input == strike), "the strike is sent");
    let paged = alerts.try_recv().expect("the strike pages");
    assert_eq!(paged["alert"], "watch_proof_submitted");
    assert!(prover.proofs.epochs[&2].reward.as_ref().is_some_and(|reward| reward.recipient == RECIPIENT));
}

#[tokio::test(start_paused = true)]
async fn a_transaction_above_a_nonce_no_kept_transaction_holds_is_kept_until_its_own_nonce_is_used() {
    let chain = Fake::default();
    *chain.lands.lock().unwrap() = false;
    let mut prover = prover(&scratch_dir("watch-prove-gap"));
    prover.consider(&chain, &chain.now(), (2, 10), &[checkpoint(2, 10, 9), head(2, 10, 1)]).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    prover.consider(&chain, &chain.now(), (3, 20), &[checkpoint(3, 20, 9), head(3, 20, 1)]).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    let later = chain.sent().into_iter().find(|tx| tx.nonce == 1).expect("epoch 3's commitment at nonce 1");
    // Epoch 2's commitment at nonce 0 is no longer kept, and its nonce is unused at the agreed block.
    prover.proofs.epochs.remove(&2);
    prover.advance(&chain, &chain.now()).await.unwrap();
    let Some(Stage::Committing { sent }) = prover.proofs.epochs[&3].proof.as_ref().map(|proof| proof.stage.clone())
    else {
        panic!("epoch 3's commitment stays kept")
    };
    assert_eq!(sent.hash, later.hash, "a transaction that may still land is not signed again");
    assert_eq!(chain.sent().iter().filter(|tx| tx.nonce == 0).count(), 1, "nor is another signed below it");
}

#[tokio::test(start_paused = true)]
async fn a_seq_stays_scheduled_while_its_strike_waits_to_be_final_so_a_pair_a_reorganisation_sets_aside_is_taken_again()
{
    let chain = Fake::default();
    *chain.lag.lock().unwrap() = None;
    let mut prover = prover(&scratch_dir("watch-prove-landed-seq"));
    let artefacts = [checkpoint(2, 10, 9), head(2, 10, 1)];
    prover.consider(&chain, &chain.now(), (2, 10), &artefacts).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert!(prover.proofs.epochs[&2].reward.is_some(), "the strike landed and claimed");
    let landed = prover.consider(&chain, &chain.now(), (2, 10), &artefacts).await.unwrap();
    assert!(!landed, "the seq is not done with while the strike is not final");
    // A reorganisation undoes the strike before its block is final, and the strike sent again would revert.
    chain.reorg();
    *chain.lag.lock().unwrap() = Some(0);
    let strike = Bytes::from(artefact::strike_call(&artefacts[0], &artefacts[1], RECIPIENT));
    let refusal = crate::watch::prove::artefact::NotDisputeContract { account: FAULT_PROOF }.abi_encode();
    *chain.reverts.lock().unwrap() = Some((strike, refusal.into()));
    prover.advance(&chain, &chain.now()).await.unwrap();
    prover.failing.clear();
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert!(prover.proofs.epochs[&2].proof.is_none(), "the pair is set aside");
    assert!(!prover.consider(&chain, &chain.now(), (2, 10), &artefacts).await.unwrap(), "and keeps its seq");
    *chain.reverts.lock().unwrap() = None;
    tokio::time::advance(RETRY_AFTER).await;
    prover.consider(&chain, &chain.now(), (2, 10), &artefacts).await.unwrap();
    assert!(prover.proofs.epochs[&2].proof.is_some(), "its time come, the pair is taken again");
}

#[tokio::test(start_paused = true)]
async fn a_strike_a_reorganisation_undid_before_its_block_was_final_is_committed_and_struck_again() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let chain = Fake::default();
    *chain.lag.lock().unwrap() = None;
    let mut prover = prover(&scratch_dir("watch-prove-reorg"));
    prover.consider(&chain, &chain.now(), (2, 10), &[checkpoint(2, 10, 9), head(2, 10, 1)]).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert_eq!(alerts.try_recv().expect("the strike pages")["alert"], "watch_proof_submitted");
    assert!(matches!(prover.proofs.epochs[&2].proof.as_ref().unwrap().stage, Stage::Landed { .. }));
    // The commitment and the strike are undone before their blocks are final.
    chain.reorg();
    *chain.lag.lock().unwrap() = Some(0);
    prover.advance(&chain, &chain.now()).await.unwrap();
    let paged = alerts.try_recv().expect("an undone strike pages");
    assert_eq!(paged["alert"], "watch_proof_failed");
    let proof = prover.proofs.epochs[&2].proof.clone().expect("the proof is kept");
    assert!(matches!(proof.stage, Stage::Planned) && proof.committed.is_none(), "{proof:?}");
    assert!(prover.proofs.epochs[&2].reward.is_none(), "the reward went with the strike");
    prover.failing.clear();
    prover.advance(&chain, &chain.now()).await.unwrap();
    let commits = chain.sent().into_iter().filter(|tx| commitCall::abi_decode(&tx.input).is_ok()).count();
    let strikes = chain.sent().into_iter().filter(|tx| strikeCall::abi_decode(&tx.input).is_ok()).count();
    assert_eq!((commits, strikes), (2, 2), "committed and struck again");
    assert_eq!(alerts.try_recv().expect("the strike pages again")["alert"], "watch_proof_submitted");
    assert!(prover.proofs.epochs[&2].proof.is_none(), "final this time, the proof is done");
    assert!(prover.proofs.epochs[&2].reward.is_some());
}

#[tokio::test(start_paused = true)]
async fn a_strike_left_behind_a_commitment_a_reorganisation_undid_commits_again_at_the_nonce_it_freed() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let chain = Fake::default();
    *chain.lands.lock().unwrap() = false;
    let mut prover = prover(&scratch_dir("watch-prove-reorg-gap"));
    prover.consider(&chain, &chain.now(), (2, 10), &[checkpoint(2, 10, 9), head(2, 10, 1)]).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    chain.land_all();
    prover.advance(&chain, &chain.now()).await.unwrap();
    let Some(Stage::Striking { sent: strike }) = prover.proofs.epochs[&2].proof.as_ref().map(|p| p.stage.clone())
    else {
        panic!("the strike waits at nonce 1")
    };
    assert_eq!(strike.nonce, 1);
    // The commitment at nonce 0 is undone, and the strike waits behind a nonce no transaction holds.
    chain.reorg();
    tokio::time::advance(STUCK_AFTER + RESEND_AFTER).await;
    prover.advance(&chain, &chain.now()).await.unwrap();
    let paged = alerts.try_recv().expect("a strike blocked behind an unheld nonce pages");
    assert!(paged["message"].contains("waited behind nonce 1"), "{paged:?}");
    assert!(prover.proofs.orphans.iter().any(|kept| kept.hash == strike.hash), "kept as an orphan, as it may land");
    assert!(matches!(prover.proofs.epochs[&2].proof.as_ref().unwrap().stage, Stage::Planned));
    prover.failing.clear();
    prover.advance(&chain, &chain.now()).await.unwrap();
    // The new commitment and the strike left behind it land before the next poll, whose mined nonce passes both.
    chain.land_all();
    prover.advance(&chain, &chain.now()).await.unwrap();
    let commits: Vec<u64> =
        chain.sent().iter().filter(|tx| commitCall::abi_decode(&tx.input).is_ok()).map(|tx| tx.nonce).collect();
    assert_eq!(commits, [0, 0], "the commitment is signed again at the nonce the reorganisation freed");
    assert!(prover.proofs.epochs[&2].reward.is_some(), "and the strike follows it");
    assert_eq!(strike_nonces(&chain), BTreeSet::from([1]), "the strike left behind lands, and no other is signed");
    let account = prover.account.address;
    assert!(chain.sent().iter().all(|tx| tx.to != account), "the new commitment holds the nonce below: no transfer");
    let landed = chain.landed.lock().unwrap().receipts.keys().map(|hash| hash.to_string()).collect::<BTreeSet<_>>();
    let paged = std::iter::from_fn(|| alerts.try_recv().ok()).find(|page| page["alert"] == "watch_proof_submitted");
    let named = paged.expect("the strike pages")["transaction"].clone();
    assert!(landed.contains(&named), "the page names the strike that landed: {named}");
}

#[tokio::test(start_paused = true)]
async fn a_strike_left_behind_a_commitment_another_account_sent_is_followed_once_a_transfer_fills_the_nonce_below() {
    let chain = Fake::default();
    *chain.lands.lock().unwrap() = false;
    let mut prover = prover(&scratch_dir("watch-prove-reorg-gap-replayed"));
    let (forged, head) = (checkpoint(2, 10, 9), head(2, 10, 1));
    prover.consider(&chain, &chain.now(), (2, 10), &[forged.clone(), head.clone()]).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    chain.land_all();
    prover.advance(&chain, &chain.now()).await.unwrap();
    chain.reorg();
    // Another account sends the same commitment, so the chain holds it while the account's nonce 0 stays unused.
    {
        let mut landed = chain.landed.lock().unwrap();
        landed.blocks += 1;
        let block = 100 + landed.blocks;
        landed.commitments.insert(commitment(&forged.artefact(), &head.artefact(), RECIPIENT), (block, block));
    }
    tokio::time::advance(STUCK_AFTER + RESEND_AFTER).await;
    prover.advance(&chain, &chain.now()).await.unwrap();
    *chain.lands.lock().unwrap() = true;
    let account = prover.account.address;
    // With no gas estimate the providers agree on, no transfer is signed, as a floor alone could leave it refused.
    *chain.no_estimate.lock().unwrap() = true;
    prover.failing.clear();
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert!(chain.sent().iter().all(|tx| tx.to != account), "no transfer without an estimate");
    assert!(prover.orphaned_strike(prover.proofs.epochs[&2].proof.as_ref().unwrap()).is_some(), "the strike waits");
    *chain.no_estimate.lock().unwrap() = false;
    prover.failing.clear();
    prover.advance(&chain, &chain.now()).await.unwrap();
    // The next poll reads the strike's nonce used.
    prover.advance(&chain, &chain.now()).await.unwrap();
    let fills: Vec<u64> = chain.sent().iter().filter(|tx| tx.to == account).map(|tx| tx.nonce).collect();
    assert_eq!(fills, [0], "a transfer of nothing fills the nonce below the strike");
    assert_eq!(strike_nonces(&chain), BTreeSet::from([1]), "and the strike left behind lands");
    assert!(prover.proofs.epochs[&2].reward.as_ref().is_some_and(|reward| reward.recipient == RECIPIENT));
}

/// The nonces of every strike the chain took.
fn strike_nonces(chain: &Fake) -> BTreeSet<u64> {
    chain.sent().iter().filter(|tx| strikeCall::abi_decode(&tx.input).is_ok()).map(|tx| tx.nonce).collect()
}

#[tokio::test(start_paused = true)]
async fn a_strike_left_behind_that_lands_at_its_new_commitments_block_number_is_struck_once_more_to_claim() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let chain = Fake::default();
    *chain.lands.lock().unwrap() = false;
    let dir = scratch_dir("watch-prove-reorg-gap-same-block");
    let mut prover = prover(&dir);
    let artefacts = [checkpoint(2, 10, 9), head(2, 10, 1)];
    prover.consider(&chain, &chain.now(), (2, 10), &artefacts).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    chain.land_all();
    prover.advance(&chain, &chain.now()).await.unwrap();
    chain.reorg();
    tokio::time::advance(STUCK_AFTER + RESEND_AFTER).await;
    prover.advance(&chain, &chain.now()).await.unwrap();
    // The new commitment and the strike left behind it land at one Ethereum block number, so the strike claims nothing.
    *chain.contract_number.lock().unwrap() = Some(500);
    *chain.lands.lock().unwrap() = true;
    prover.failing.clear();
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert!(prover.proofs.epochs[&2].reward.is_none(), "nothing is claimed yet");
    let proof = prover.proofs.epochs[&2].proof.clone().expect("the proof is kept");
    assert!(proof.restruck.is_some() && matches!(proof.stage, Stage::Committed), "{proof:?}");
    let first = proof.restruck.expect("the strike that claimed nothing").to_string();
    let mut submitted = || {
        let pages: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
        pages
            .into_iter()
            .filter(|page| page["alert"] == "watch_proof_submitted")
            .map(|page| page["transaction"].clone())
    };
    assert!(submitted().any(|transaction| transaction == first), "the strike pages");
    // A start before the next strike lands pages the first again, as its page may have been lost with the process.
    let _restarted = super::prover(&dir);
    assert!(submitted().any(|transaction| transaction == first), "a start pages it again");
    // Once the block number passes the commitment's, the strike sent once more would revert, so the pair is set aside
    // with the first strike's page, which a start sends again.
    *chain.contract_number.lock().unwrap() = Some(501);
    let strike = Bytes::from(artefact::strike_call(&artefacts[0], &artefacts[1], RECIPIENT));
    let refusal = crate::watch::prove::artefact::NotDisputeContract { account: FAULT_PROOF }.abi_encode();
    *chain.reverts.lock().unwrap() = Some((strike, refusal.into()));
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert!(prover.proofs.epochs[&2].proof.is_none(), "set aside");
    let _restarted = super::prover(&dir);
    assert!(submitted().any(|transaction| transaction == first), "a start pages it again from the pair set aside");
    // Taken again, the strike is sent once more and claims the reward.
    *chain.reverts.lock().unwrap() = None;
    tokio::time::advance(RETRY_AFTER).await;
    prover.failing.clear();
    prover.consider(&chain, &chain.now(), (2, 10), &prover.aside_at(2, 10)).await.unwrap();
    assert_eq!(prover.proofs.epochs[&2].proof.as_ref().and_then(|proof| proof.restruck), first.parse().ok());
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert_eq!(strike_nonces(&chain), BTreeSet::from([1, 2]), "the one left behind and one more");
    assert!(prover.proofs.epochs[&2].reward.as_ref().is_some_and(|reward| reward.recipient == RECIPIENT));
}

#[tokio::test(start_paused = true)]
async fn a_reward_paid_at_a_block_not_yet_final_is_settled_again_when_a_reorganisation_undoes_the_payment() {
    let chain = Fake::default();
    // The finalized block trails the latest by five blocks, and each transaction lands in a block of its own.
    *chain.lag.lock().unwrap() = Some(5);
    let mut prover = prover(&scratch_dir("watch-prove-paid-final"));
    prover.consider(&chain, &chain.now(), (2, 10), &[checkpoint(2, 10, 9), head(2, 10, 1)]).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    *chain.time.lock().unwrap() = 1_000 + WINDOW_SECS;
    prover.advance(&chain, &chain.now()).await.unwrap();
    let settles = || chain.sent().iter().filter(|tx| settleCall::abi_decode(&tx.input).is_ok()).count();
    assert_eq!(settles(), 1);
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert!(prover.proofs.epochs[&2].reward.is_some(), "paid at a block that is not final, the reward is kept");
    // A reorganisation undoes the payment.
    chain.landed.lock().unwrap().paid_at = None;
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert_eq!(settles(), 2, "settled again");
    *chain.lag.lock().unwrap() = Some(0);
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert!(prover.proofs.epochs[&2].reward.is_none(), "once a final block shows it paid, it is done");
}

#[tokio::test(start_paused = true)]
async fn a_commitment_a_reorganisation_undid_before_the_strike_is_committed_again_and_nothing_is_revealed() {
    let chain = Fake::default();
    // The strike waits for the block number to pass the commitment's.
    *chain.contract_number.lock().unwrap() = Some(500);
    let mut prover = prover(&scratch_dir("watch-prove-recommit"));
    prover.consider(&chain, &chain.now(), (2, 10), &[checkpoint(2, 10, 9), head(2, 10, 1)]).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert!(matches!(prover.proofs.epochs[&2].proof.as_ref().unwrap().stage, Stage::Committed));
    chain.reorg();
    prover.advance(&chain, &chain.now()).await.unwrap();
    let count = |call: fn(&Bytes) -> bool| chain.sent().iter().filter(|tx| call(&tx.input)).count();
    let (commits, strikes) =
        (|input: &Bytes| commitCall::abi_decode(input).is_ok(), |input: &Bytes| strikeCall::abi_decode(input).is_ok());
    assert_eq!((count(commits), count(strikes)), (2, 0), "committed again, and the pair not revealed");
    *chain.contract_number.lock().unwrap() = Some(501);
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert_eq!(count(strikes), 1);
    assert!(prover.proofs.epochs[&2].reward.is_some(), "the strike claims over the commitment the chain holds");
}

#[tokio::test(start_paused = true)]
async fn a_reward_a_proof_committed_earlier_took_over_before_the_strike_was_final_is_let_go_without_striking_again() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let chain = Fake::default();
    *chain.lag.lock().unwrap() = None;
    let mut prover = prover(&scratch_dir("watch-prove-fair-takeover"));
    prover.consider(&chain, &chain.now(), (2, 10), &[checkpoint(2, 10, 9), head(2, 10, 1)]).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert_eq!(alerts.try_recv().expect("the strike pages")["alert"], "watch_proof_submitted");
    // A rival whose commitment is earlier takes the reward over before the strike's block is final.
    let latest = chain.latest();
    chain.landed.lock().unwrap().rewards.push((latest, (OTHER, 50, 1_000 + WINDOW_SECS, bond())));
    *chain.lag.lock().unwrap() = Some(0);
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert!(alerts.try_recv().is_err(), "a fair takeover pages nothing");
    let strikes = chain.sent().iter().filter(|tx| strikeCall::abi_decode(&tx.input).is_ok()).count();
    assert_eq!(strikes, 1, "and is not struck for again");
    assert!(prover.proofs.epochs[&2].proof.is_none() && prover.proofs.epochs[&2].reward.is_none());
}

#[tokio::test(start_paused = true)]
async fn a_strike_that_claims_nothing_pages_as_the_providers_agree_its_receipt_shows_and_waits_for_one() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    // The providers agree the seal's strike reverted: another proof struck the epoch, and nothing pages.
    let chain = Fake::default();
    *chain.misreports.lock().unwrap() = true;
    let mut prover = prover(&scratch_dir("watch-prove-receipt-reverted"));
    prover.consider(&chain, &chain.now(), (2, 10), &[checkpoint(2, 10, 9), seal(2, 10, 1)]).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert!(std::iter::from_fn(|| alerts.try_recv().ok()).all(|alert| alert["alert"] != "watch_proof_submitted"));
    // No majority shows a receipt: the strike waits, then pages as the watcher's own.
    let chain = Fake::default();
    *chain.hides_receipts.lock().unwrap() = true;
    let mut waiting = super::prover(&scratch_dir("watch-prove-receipt-hidden"));
    waiting.consider(&chain, &chain.now(), (2, 10), &[checkpoint(2, 10, 9), seal(2, 10, 1)]).await.unwrap();
    waiting.advance(&chain, &chain.now()).await.unwrap();
    waiting.advance(&chain, &chain.now()).await.unwrap();
    assert!(alerts.try_recv().is_err(), "it waits for a receipt");
    tokio::time::advance(Duration::from_secs(30)).await;
    waiting.advance(&chain, &chain.now()).await.unwrap();
    assert_eq!(alerts.try_recv().expect("then it pages")["alert"], "watch_proof_submitted");
}

#[tokio::test(start_paused = true)]
async fn an_orphaned_transaction_is_sent_again_until_the_mined_nonce_passes_it() {
    let chain = Fake::default();
    *chain.lands.lock().unwrap() = false;
    let mut prover = prover(&scratch_dir("watch-prove-orphan"));
    let orphan = prover.account.sign(0, account::Gas::at(1, 0, 100_000), FAULT_PROOF, Bytes::from_static(b"\x01"));
    prover.orphan(&orphan);
    assert_eq!(prover.proofs.kept_nonces().into_iter().collect::<Vec<_>>(), [0], "it holds its nonce");
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert_eq!(chain.sent().last().map(|tx| tx.hash), Some(orphan.hash), "sent again, as it may still land");
    *chain.used.lock().unwrap() = 1;
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert!(prover.proofs.orphans.is_empty(), "let go once its nonce is used");
}

#[tokio::test(start_paused = true)]
async fn an_orphan_that_waits_too_long_is_signed_again_at_its_nonce_only_at_fees_the_balance_pays() {
    let chain = Fake::default();
    *chain.lands.lock().unwrap() = false;
    let mut prover = prover(&scratch_dir("watch-prove-orphan-reprice"));
    let orphan = prover.account.sign(0, account::Gas::at(1, 0, 100_000), FAULT_PROOF, Bytes::from_static(b"\x01"));
    prover.orphan(&orphan);
    prover.advance(&chain, &chain.now()).await.unwrap();
    // Waiting too long with a balance that pays no higher fee, it is left as it is.
    *chain.balance.lock().unwrap() = U256::ZERO;
    tokio::time::advance(STUCK_AFTER).await;
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert_eq!(prover.proofs.orphans[0].hash, orphan.hash, "nothing the balance cannot pay is signed");
    assert!(chain.sent().iter().all(|tx| tx.hash == orphan.hash));
    // Funded, it is signed again at its nonce, above its own fees and the chain's.
    *chain.balance.lock().unwrap() = U256::from(10u64).pow(U256::from(18u64));
    tokio::time::advance(STUCK_AFTER).await;
    prover.advance(&chain, &chain.now()).await.unwrap();
    let replaced = prover.proofs.orphans[0].clone();
    assert!(replaced.hash != orphan.hash && replaced.nonce == 0, "{replaced:?}");
    let sent = chain.sent();
    let last = sent.last().unwrap();
    assert_eq!(last.hash, replaced.hash, "and sent");
    assert!(last.max_fee > sent[0].max_fee && last.max_fee >= 20_000_000, "{last:?}");
}
