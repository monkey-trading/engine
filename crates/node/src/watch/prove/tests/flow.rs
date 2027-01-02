//! A proof from its pair to its reward: commit, strike once the commitment is in an agreed block, settle once due; a
//! seal's strike; a pair whose strike would revert giving way to the next; an epoch an earlier proof struck; and a
//! strike sent again to take a reward over.

use alloy::sol_types::SolError;

use super::*;
use crate::test_support::capture_alerts_and_resolutions;
use crate::watch::prove::artefact::NotDisputeContract;

#[tokio::test(start_paused = true)]
async fn a_conflict_that_pays_is_committed_struck_once_the_commitment_is_agreed_and_its_reward_collected() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let chain = Fake::default();
    let mut prover = prover(&scratch_dir("watch-prove-pays"));
    let (forged, head) = (checkpoint(2, 10, 9), head(2, 10, 1));
    assert!(!prover.consider(&chain, &chain.now(), (2, 10), &[forged.clone(), head.clone()]).await.unwrap());
    prover.advance(&chain, &chain.now()).await.unwrap();

    let sent = chain.sent();
    assert_eq!(sent.len(), 2, "the commitment, then the strike, in one poll: {sent:?}");
    let commitment = commitment(&forged.artefact(), &head.artefact(), RECIPIENT);
    assert_eq!(
        sent[0].input,
        Bytes::from(commitCall { commitment }.abi_encode()),
        "the commitment names neither artefact"
    );
    assert_eq!(sent[1].input, Bytes::from(artefact::strike_call(&forged, &head, RECIPIENT)));
    assert!(sent.iter().all(|tx| tx.to == FAULT_PROOF));
    assert_eq!((sent[0].nonce, sent[1].nonce), (0, 1));
    assert!(chain.block_of(sent[1].hash) > chain.block_of(sent[0].hash));
    let paged = alerts.try_recv().expect("the landed strike pages");
    assert_eq!((paged["alert"].as_str(), paged["level"].as_str()), ("watch_proof_submitted", "ERROR"));
    assert_eq!(paged["transaction"], format!("{}", sent[1].hash));
    assert_eq!((paged["epoch"].as_str(), paged["seq"].as_str()), ("2", "10"));
    assert!(paged["message"].contains("claimed the epoch's reward"), "{paged:?}");
    assert!(paged["message"].contains("paused withdrawals"), "the strike's own event says it paused: {paged:?}");
    let owed = prover.proofs.epochs[&2].reward.clone().expect("the reward is owed to the recipient");
    assert_eq!((owed.recipient, owed.settles_at), (RECIPIENT, 1_000 + WINDOW_SECS));

    // Not before it settles; then the settlement goes, lands, and the reward is let go.
    *chain.time.lock().unwrap() = 1_000 + WINDOW_SECS - 1;
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert_eq!(chain.sent().len(), 2, "nothing is settled before it is due");
    *chain.time.lock().unwrap() = 1_000 + WINDOW_SECS;
    prover.advance(&chain, &chain.now()).await.unwrap();
    let sent = chain.sent();
    assert_eq!((sent.len(), sent[2].input.clone()), (3, Bytes::from(settleCall { epoch: 2 }.abi_encode())));
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert!(prover.proofs.epochs[&2].reward.is_none(), "a paid reward is let go");
    assert!(alerts.try_recv().is_err(), "nothing else pages");
}

#[tokio::test(start_paused = true)]
async fn the_strike_waits_until_a_voted_read_finds_the_commitment_whatever_a_receipt_says() {
    let chain = Fake::default();
    *chain.lands.lock().unwrap() = false;
    let mut prover = prover(&scratch_dir("watch-prove-agreed"));
    prover.consider(&chain, &chain.now(), (2, 10), &[checkpoint(2, 10, 9), head(2, 10, 1)]).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert_eq!(chain.sent().len(), 1, "the commitment alone, while it has not landed");
    // A receipt the agreed block does not hold yet: the strike still waits.
    chain.land_all();
    let behind = observed(100, 1_000);
    prover.advance(&chain, &behind).await.unwrap();
    assert_eq!(chain.sent().len(), 1, "no strike before a voted read at an agreed block finds the commitment");
    *chain.lands.lock().unwrap() = true;
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert_eq!(chain.sent().len(), 2, "struck once the agreed block holds the commitment");
}

#[tokio::test(start_paused = true)]
async fn the_strike_waits_until_a_later_transaction_reads_a_later_block_number_than_the_commitments() {
    let chain = Fake::default();
    // As on Arbitrum, every block's contracts read one Ethereum block's number for a while.
    *chain.contract_number.lock().unwrap() = Some(500);
    let mut prover = prover(&scratch_dir("watch-prove-block-number"));
    prover.consider(&chain, &chain.now(), (2, 10), &[checkpoint(2, 10, 9), head(2, 10, 1)]).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert_eq!(chain.sent().len(), 1, "the commitment alone: a strike now would read its number and pay nothing");
    *chain.contract_number.lock().unwrap() = Some(501);
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert_eq!(chain.sent().len(), 2, "struck once a later transaction reads a later number");
    assert!(prover.proofs.epochs[&2].reward.is_some(), "and it claims the reward");
}

#[tokio::test(start_paused = true)]
async fn a_conflict_that_holds_a_seal_is_struck_at_once_with_no_commitment_and_pays_nothing() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let chain = Fake::default();
    let mut prover = prover(&scratch_dir("watch-prove-seal"));
    let (forged, seal) = (checkpoint(2, 10, 9), seal(2, 10, 1));
    prover.consider(&chain, &chain.now(), (2, 10), &[forged.clone(), seal.clone()]).await.unwrap();
    assert_eq!(prover.proofs.epochs[&2].proof.as_ref().unwrap().commitment, None);
    prover.advance(&chain, &chain.now()).await.unwrap();
    let sent = chain.sent();
    assert_eq!(sent.len(), 1, "the strike alone: {sent:?}");
    assert_eq!(sent[0].input, Bytes::from(artefact::strike_call(&forged, &seal, RECIPIENT)));
    let paged = alerts.try_recv().expect("the strike pages");
    assert_eq!(paged["alert"], "watch_proof_submitted");
    assert!(paged["message"].contains("signed with ECDSA alone, so it pays nothing"), "{paged:?}");
    assert!(prover.proofs.epochs[&2].reward.is_none() && prover.proofs.epochs[&2].proof.is_none());
}

/// A chain on which the strike of the forged checkpoint and the head at seq 10 of epoch 2 reverts, and the three
/// artefacts there: the forged checkpoint, the head and a seal.
fn reverting() -> (Fake, [Signed; 3]) {
    let chain = Fake::default();
    let (forged, head, seal) = (checkpoint(2, 10, 9), head(2, 10, 1), seal(2, 10, 1));
    let reverting = Bytes::from(artefact::strike_call(&forged, &head, RECIPIENT));
    let refusal = NotDisputeContract { account: FAULT_PROOF }.abi_encode();
    *chain.reverts.lock().unwrap() = Some((reverting, refusal.into()));
    (chain, [forged, head, seal])
}

#[tokio::test(start_paused = true)]
async fn a_pair_whose_strike_would_revert_pages_and_gives_way_to_the_next_pair() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let (chain, artefacts) = reverting();
    let [forged, _, seal] = artefacts.clone();
    let mut prover = prover(&scratch_dir("watch-prove-revert"));
    prover.consider(&chain, &chain.now(), (2, 10), &artefacts).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert_eq!(chain.sent().len(), 1, "the commitment lands, but the strike that would revert is not sent");
    let paged = alerts.try_recv().expect("the failure pages");
    assert_eq!((paged["alert"].as_str(), paged["epoch"].as_str()), ("watch_proof_failed", "2"));
    assert!(paged["message"].contains("NotDisputeContract"), "{paged:?}");
    // The next poll takes the next pair, which strikes, and the failure resolves.
    prover.failing.clear();
    prover.consider(&chain, &chain.now(), (2, 10), &artefacts).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    let sent = chain.sent();
    assert_eq!(sent.last().unwrap().input, Bytes::from(artefact::strike_call(&forged, &seal, RECIPIENT)));
    assert_eq!(alerts.try_recv().expect("the strike pages")["alert"], "watch_proof_submitted");
    assert_eq!(resolved.try_recv().expect("the failure resolves")["alert_resolved"], "watch_proof_failed");
}

#[tokio::test(start_paused = true)]
async fn a_pair_whose_strike_would_revert_is_set_aside_not_forgotten_and_taken_again_once_its_time_comes() {
    let (chain, artefacts) = reverting();
    let [forged, head, _] = artefacts.clone();
    let mut prover = prover(&scratch_dir("watch-prove-aside"));
    prover.consider(&chain, &chain.now(), (2, 10), &artefacts).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    let tried = &prover.proofs.epochs[&2].tried;
    assert!(!tried.contains(&pair_id(&forged, &head)), "the pair is not kept as tried, which would hold it for good");
    *chain.reverts.lock().unwrap() = None;
    prover.failed_pairs.clear();
    assert!(!prover.consider(&chain, &chain.now(), (2, 10), &artefacts).await.unwrap());
    let retaken = prover.proofs.epochs[&2].proof.as_ref().expect("the pair is taken again");
    assert_eq!((&retaken.a, &retaken.b), (&forged, &head));
}

#[tokio::test(start_paused = true)]
async fn a_pair_set_aside_is_kept_with_its_artefacts_and_taken_again_after_a_restart_from_them_alone() {
    let dir = scratch_dir("watch-prove-aside-kept");
    let chain = Fake::default();
    let (forged, head) = (checkpoint(2, 10, 9), head(2, 10, 1));
    let reverting = Bytes::from(artefact::strike_call(&forged, &head, RECIPIENT));
    let refusal = NotDisputeContract { account: FAULT_PROOF }.abi_encode();
    *chain.reverts.lock().unwrap() = Some((reverting, refusal.into()));
    let mut first = prover(&dir);
    first.consider(&chain, &chain.now(), (2, 10), &[forged.clone(), head.clone()]).await.unwrap();
    first.advance(&chain, &chain.now()).await.unwrap();
    assert!(first.proofs.epochs[&2].proof.is_none(), "the pair is set aside");
    drop(first);

    // Restarted, with the caches that held the artefacts no longer holding them, the pair is taken again from what was
    // kept of it.
    *chain.reverts.lock().unwrap() = None;
    let mut restarted = prover(&dir);
    assert_eq!(restarted.aside_seqs(), BTreeSet::from([(2, 10)]));
    let kept = restarted.aside_at(2, 10);
    assert_eq!(kept, [forged.clone(), head.clone()]);
    restarted.consider(&chain, &chain.now(), (2, 10), &kept).await.unwrap();
    let retaken = restarted.proofs.epochs[&2].proof.as_ref().expect("the pair is taken again");
    assert_eq!((&retaken.a, &retaken.b), (&forged, &head));
    assert!(restarted.aside_seqs().is_empty(), "the proof keeps its artefacts now");
}

#[tokio::test(start_paused = true)]
async fn a_pair_set_aside_that_a_final_strike_leaves_nothing_to_do_is_let_go_for_good() {
    let dir = scratch_dir("watch-prove-aside-pruned");
    let chain = Fake::default();
    let (forged, seal) = (checkpoint(2, 10, 9), seal(2, 10, 1));
    let reverting = Bytes::from(artefact::strike_call(&forged, &seal, RECIPIENT));
    let refusal = NotDisputeContract { account: FAULT_PROOF }.abi_encode();
    *chain.reverts.lock().unwrap() = Some((reverting, refusal.into()));
    let mut prover = prover(&dir);
    prover.consider(&chain, &chain.now(), (2, 10), &[forged.clone(), seal.clone()]).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert_eq!(prover.aside_seqs(), BTreeSet::from([(2, 10)]), "set aside");
    // Another proof strikes the epoch, and its block is final: a pair that pays nothing is left nothing to do.
    chain.landed.lock().unwrap().struck.insert(2, 90);
    tokio::time::advance(RETRY_AFTER).await;
    assert!(prover.consider(&chain, &chain.now(), (2, 10), &[forged, seal]).await.unwrap());
    assert!(super::prover(&dir).aside_seqs().is_empty(), "let go, and kept so");
}

#[tokio::test(start_paused = true)]
async fn at_its_bound_a_pair_set_aside_stays_and_a_new_pair_that_pays_takes_only_the_place_of_one_that_pays_nothing() {
    let mut prover = prover(&scratch_dir("watch-prove-aside-bound"));
    let proof = |a: Signed, b: Signed| Proof {
        seq: a.seq,
        a,
        b,
        recipient: RECIPIENT,
        fault_proof: FAULT_PROOF,
        commitment: None,
        committed: None,
        stage: Stage::Planned,
        restruck: None,
    };
    // A pair that pays nothing, then pairs that pay, to the bound.
    prover.set_aside(2, &proof(checkpoint(2, 1, 9), seal(2, 1, 1))).unwrap();
    for seq in 2..=ASIDE_HELD as u64 {
        prover.set_aside(2, &proof(checkpoint(2, seq, 9), head(2, seq, 1))).unwrap();
    }
    assert_eq!(prover.aside_seqs().len(), ASIDE_HELD);
    // Past it, a pair that pays takes the place of the one that pays nothing.
    prover.set_aside(2, &proof(checkpoint(2, 100, 9), head(2, 100, 1))).unwrap();
    let seqs = prover.aside_seqs();
    assert!(!seqs.contains(&(2, 1)) && seqs.contains(&(2, 100)), "{seqs:?}");
    // Once every pair kept pays, a new one is left to the caches that gave it, and the oldest stays.
    prover.set_aside(2, &proof(checkpoint(2, 101, 9), head(2, 101, 1))).unwrap();
    let seqs = prover.aside_seqs();
    assert!(seqs.contains(&(2, 2)) && !seqs.contains(&(2, 101)), "{seqs:?}");
}

#[tokio::test(start_paused = true)]
async fn a_seq_whose_pair_is_set_aside_stays_scheduled_once_every_other_pair_is_proven() {
    let (chain, artefacts) = reverting();
    let mut prover = prover(&scratch_dir("watch-prove-aside-scheduled"));
    prover.consider(&chain, &chain.now(), (2, 10), &artefacts).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    prover.failing.clear();
    prover.consider(&chain, &chain.now(), (2, 10), &artefacts).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert!(prover.proofs.epochs[&2].proof.is_none(), "the next pair's strike landed");
    assert!(
        !prover.consider(&chain, &chain.now(), (2, 10), &artefacts).await.unwrap(),
        "the pair set aside keeps the seq"
    );
}

#[tokio::test(start_paused = true)]
async fn a_pair_whose_commitment_is_on_the_chain_already_sends_only_its_strike() {
    let chain = Fake::default();
    let (forged, head) = (checkpoint(2, 10, 9), head(2, 10, 1));
    let committed = commitment(&forged.artefact(), &head.artefact(), RECIPIENT);
    chain.landed.lock().unwrap().commitments.insert(committed, (90, 90));
    let mut prover = prover(&scratch_dir("watch-prove-committed"));
    prover.consider(&chain, &chain.now(), (2, 10), &[forged.clone(), head.clone()]).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    let sent = chain.sent();
    assert_eq!(sent.len(), 1, "no second commitment: {sent:?}");
    assert_eq!(sent[0].input, Bytes::from(artefact::strike_call(&forged, &head, RECIPIENT)));
}

#[tokio::test(start_paused = true)]
async fn an_epoch_an_earlier_proof_struck_is_proven_again_only_to_claim_a_reward_no_proof_has_claimed() {
    let (_guard, _, mut resolved) = capture_alerts_and_resolutions();
    let chain = Fake::default();
    chain.set_view(FAULT_PROOF, strikesCall { epoch: 2 }, U256::from(1).abi_encode());
    let mut struck = prover(&scratch_dir("watch-prove-earlier"));
    assert!(struck.consider(&chain, &chain.now(), (2, 10), &[checkpoint(2, 10, 9), seal(2, 10, 1)]).await.unwrap());
    assert!(struck.proofs.epochs.get(&2).is_none_or(|held| held.proof.is_none()), "a seal adds nothing to it");
    let settled = resolved.try_recv().expect("an earlier proof settles any failure the epoch paged");
    assert_eq!((settled["alert_resolved"].as_str(), settled["epoch"].as_str()), ("watch_proof_failed", "2"));
    // Its reward unclaimed, a pair that can pay is proven.
    struck.consider(&chain, &chain.now(), (2, 10), &[checkpoint(2, 10, 8), head(2, 10, 1)]).await.unwrap();
    assert!(struck.proofs.epochs[&2].proof.as_ref().is_some_and(|proof| proof.commitment.is_some()));
    // Claimed, it is not claimed again.
    let mut claimed = prover(&scratch_dir("watch-prove-earlier-claimed"));
    chain.set_view(FAULT_PROOF, rewardsCall { epoch: 2 }, reward(OTHER, 50, 9_999).to_vec());
    assert!(claimed.consider(&chain, &chain.now(), (2, 10), &[checkpoint(2, 10, 9), head(2, 10, 1)]).await.unwrap());
    assert!(claimed.proofs.epochs.get(&2).is_none_or(|held| held.proof.is_none()), "a claimed reward is not");
}

#[tokio::test(start_paused = true)]
async fn an_epoch_the_store_marks_struck_for_another_epochs_strike_is_still_struck_by_a_pair_that_pays_nothing() {
    alloy::sol! {
        function epochStruck(uint64 epoch) external view returns (bool);
    }
    let chain = Fake::default();
    // A strike of an older epoch under the same address paused and marked epoch 2 struck in the store; no proof of
    // epoch 2 itself has struck it.
    chain.set_view(store(), epochStruckCall { epoch: 2 }, true.abi_encode());
    let mut prover = prover(&scratch_dir("watch-prove-side-struck"));
    let (forged, seal) = (checkpoint(2, 10, 9), seal(2, 10, 1));
    prover.consider(&chain, &chain.now(), (2, 10), &[forged.clone(), seal.clone()]).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    let sent = chain.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].input, Bytes::from(artefact::strike_call(&forged, &seal, RECIPIENT)), "the epoch is struck");
}

#[tokio::test(start_paused = true)]
async fn a_pair_an_earlier_proof_leaves_nothing_to_do_is_passed_over_for_good_only_once_that_proof_is_final() {
    let chain = Fake::default();
    // Another proof struck the epoch in block 105, which is not final while the finalized block is 100.
    {
        let mut landed = chain.landed.lock().unwrap();
        landed.blocks = 10;
        landed.struck.insert(2, 105);
        landed.landed_in.insert(B256::repeat_byte(0xee), 105);
    }
    *chain.lag.lock().unwrap() = Some(10);
    let mut prover = prover(&scratch_dir("watch-prove-earlier-pending"));
    let artefacts = [checkpoint(2, 10, 9), seal(2, 10, 1)];
    assert!(!prover.consider(&chain, &chain.now(), (2, 10), &artefacts).await.unwrap(), "judged again later");
    let held = prover.proofs.epochs.get(&2);
    assert!(held.is_none_or(|held| held.tried.is_empty() && held.proof.is_none()), "neither proven nor passed over");
    *chain.lag.lock().unwrap() = Some(0);
    assert!(prover.consider(&chain, &chain.now(), (2, 10), &artefacts).await.unwrap(), "final, it is done with");
    assert_eq!(prover.settled.get(&2), Some(&consider::Settled::Struck), "and kept as final");
}

#[tokio::test(start_paused = true)]
async fn epochs_proven_in_one_poll_sign_at_nonces_the_earlier_epochs_left_free() {
    let chain = Fake::default();
    let mut prover = prover(&scratch_dir("watch-prove-two-epochs"));
    prover.consider(&chain, &chain.now(), (2, 10), &[checkpoint(2, 10, 9), head(2, 10, 1)]).await.unwrap();
    prover.consider(&chain, &chain.now(), (3, 20), &[checkpoint(3, 20, 9), head(3, 20, 1)]).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    let nonces: Vec<u64> = chain.sent().iter().map(|tx| tx.nonce).collect();
    assert_eq!(nonces, [0, 1, 2, 3], "each epoch's commitment and strike at a nonce of its own");
}

#[tokio::test(start_paused = true)]
async fn a_strike_whose_commitment_is_earlier_than_the_claim_holding_the_reward_takes_it_over_in_one_strike() {
    let chain = Fake::default();
    let mut prover = prover(&scratch_dir("watch-prove-takeover"));
    let (forged, head) = (checkpoint(2, 10, 9), head(2, 10, 1));
    prover.consider(&chain, &chain.now(), (2, 10), &[forged.clone(), head.clone()]).await.unwrap();
    // A copier's claim, committed after this proof's commitment, holds the reward when the strike lands.
    chain.landed.lock().unwrap().rewards.push((0, (OTHER, 150, 1_000 + WINDOW_SECS, bond())));
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert_eq!(chain.sent().len(), 2, "one commitment and one strike");
    let reward = prover.proofs.epochs[&2].reward.clone().expect("the strike took the reward over");
    assert_eq!(reward.recipient, RECIPIENT);
}

#[tokio::test(start_paused = true)]
async fn a_strike_whose_claim_holds_no_reward_is_reported_as_such_and_keeps_nothing_to_settle() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let chain = Fake::default();
    let mut prover = prover(&scratch_dir("watch-prove-takeover-late"));
    prover.consider(&chain, &chain.now(), (2, 10), &[checkpoint(2, 10, 9), head(2, 10, 1)]).await.unwrap();
    // The claim holding the reward is past its time: the strike cannot take it over.
    chain.landed.lock().unwrap().rewards.push((0, (OTHER, 150, 1_000, bond())));
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert_eq!(chain.sent().len(), 2);
    let paged = alerts.try_recv().expect("the strike pages");
    assert!(paged["message"].contains("the reward's payout time had passed"), "{paged:?}");
    assert!(prover.proofs.epochs[&2].reward.is_none(), "nothing is left to settle for this watcher");
}

#[tokio::test(start_paused = true)]
async fn a_member_with_no_self_bond_pays_nothing_and_leaves_nothing_to_settle() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let chain = Fake { bonded: false, ..Fake::default() };
    let mut prover = prover(&scratch_dir("watch-prove-unbonded"));
    prover.consider(&chain, &chain.now(), (2, 10), &[checkpoint(2, 10, 9), head(2, 10, 1)]).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    let paged = alerts.try_recv().expect("the strike pages");
    assert!(paged["message"].contains("has no self-bond, so it pays nothing"), "{paged:?}");
    assert!(prover.proofs.epochs[&2].reward.is_none(), "a claim of nothing is not settled");
}

#[tokio::test(start_paused = true)]
async fn a_balance_below_the_minimum_warns_until_the_account_is_funded_and_a_start_ends_an_earlier_runs_warning() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let chain = Fake::default();
    let mut prover = prover(&scratch_dir("watch-prove-balance"));
    prover.check_balance(&chain, &chain.now()).await;
    let first = resolved.try_recv().expect("a start's first read ends any warning an earlier run left open");
    assert_eq!(first["alert_resolved"], "watch_balance_low");
    *chain.balance.lock().unwrap() = U256::from(10u64).pow(U256::from(15u64));
    prover.balance_read = None;
    prover.check_balance(&chain, &chain.now()).await;
    let paged = alerts.try_recv().expect("a low balance warns");
    assert_eq!((paged["alert"].as_str(), paged["level"].as_str()), ("watch_balance_low", "WARN"));
    assert_eq!(paged["account"], format!("{}", prover.account.address));
    // While low, it is read at every poll, so the warning resolves at the first poll after the account is funded.
    *chain.balance.lock().unwrap() = U256::from(10u64).pow(U256::from(18u64));
    prover.check_balance(&chain, &chain.now()).await;
    assert_eq!(resolved.try_recv().expect("funded, it resolves")["alert_resolved"], "watch_balance_low");
    *chain.balance.lock().unwrap() = U256::ZERO;
    prover.check_balance(&chain, &chain.now()).await;
    assert!(alerts.try_recv().is_err(), "funded, it is not read again before it is due");
}

#[tokio::test(start_paused = true)]
async fn a_paying_strike_that_reverts_while_the_reward_is_unclaimed_is_set_aside_and_pages() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let chain = Fake::default();
    // A strike that paid nothing struck the epoch at a final block; its reward is unclaimed.
    chain.landed.lock().unwrap().struck.insert(2, 90);
    *chain.strike_reverts.lock().unwrap() = true;
    let mut prover = prover(&scratch_dir("watch-prove-paying-revert"));
    let (forged, head) = (checkpoint(2, 10, 9), head(2, 10, 1));
    assert!(!prover.consider(&chain, &chain.now(), (2, 10), &[forged.clone(), head.clone()]).await.unwrap());
    prover.advance(&chain, &chain.now()).await.unwrap();
    let paged = alerts.try_recv().expect("the revert pages");
    assert_eq!(paged["alert"], "watch_proof_failed");
    assert!(paged["message"].contains("reward is unclaimed"), "{paged:?}");
    let held = &prover.proofs.epochs[&2];
    assert!(held.proof.is_none() && !held.tried.contains(&pair_id(&forged, &head)), "set aside, not passed over");
    assert!(prover.failed_pairs.contains_key(&pair_id(&forged, &head)));
}

#[tokio::test(start_paused = true)]
async fn a_strike_signed_with_no_agreed_estimate_takes_the_gas_floor_that_leaves_room_for_a_promotion_and_a_data_charge()
 {
    let chain = Fake::default();
    *chain.no_estimate.lock().unwrap() = true;
    let mut prover = prover(&scratch_dir("watch-prove-gas-floor"));
    let (forged, seal) = (checkpoint(2, 10, 9), seal(2, 10, 1));
    prover.consider(&chain, &chain.now(), (2, 10), &[forged.clone(), seal.clone()]).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    let sent = chain.sent();
    let strike = sent.iter().find(|tx| strikeCall::abi_decode(&tx.input).is_ok()).expect("the strike is sent");
    assert!(strike.gas >= 22_000_000, "the floor keeps the promotion's 10M and room for a data charge: {}", strike.gas);
}
