//! What becomes of a kept transaction: sent again as the same bytes after a restart, kept when every provider refused
//! it, signed again when its nonce is used by another or it waits too long, never at fees the account cannot pay, and a
//! progress file that cannot be kept, or was kept for another vault, stopping the watcher.

use super::*;
use crate::test_support::capture_alerts_and_resolutions;

#[tokio::test(start_paused = true)]
async fn a_restart_finds_its_commitment_kept_and_sends_the_same_bytes_again_before_striking() {
    let dir = scratch_dir("watch-prove-restart");
    let chain = Fake::default();
    *chain.lands.lock().unwrap() = false;
    let mut first = prover(&dir);
    let (forged, head) = (checkpoint(2, 10, 9), head(2, 10, 1));
    first.consider(&chain, &chain.now(), (2, 10), &[forged.clone(), head.clone()]).await.unwrap();
    first.advance(&chain, &chain.now()).await.unwrap();
    assert_eq!(chain.sent().len(), 1, "the commitment has not landed, so nothing is struck");
    drop(first);

    let mut restarted = prover(&dir);
    assert!(matches!(restarted.proofs.epochs[&2].proof.as_ref().unwrap().stage, Stage::Committing { .. }));
    restarted.advance(&chain, &chain.now()).await.unwrap();
    let again = chain.sent();
    assert_eq!(again.len(), 2);
    assert_eq!(again[1].raw, again[0].raw, "the same signed bytes, under the same nonce");
    chain.land_all();
    *chain.lands.lock().unwrap() = true;
    restarted.advance(&chain, &chain.now()).await.unwrap();
    let all = chain.sent();
    assert_eq!(all.last().unwrap().input, Bytes::from(artefact::strike_call(&forged, &head, RECIPIENT)));
    assert_eq!(all.last().unwrap().nonce, 1);
}

#[tokio::test(start_paused = true)]
async fn a_transaction_every_provider_refused_stays_kept_and_is_sent_again() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let chain = Fake::default();
    *chain.refuses.lock().unwrap() = true;
    let mut prover = prover(&scratch_dir("watch-prove-refused-send"));
    prover.consider(&chain, &chain.now(), (2, 10), &[checkpoint(2, 10, 9), head(2, 10, 1)]).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    let kept = prover.proofs.epochs[&2].proof.clone().unwrap();
    let Stage::Committing { sent } = kept.stage else { panic!("the refused commitment stays kept: {kept:?}") };
    assert_eq!(alerts.try_recv().expect("the refusal pages")["alert"], "watch_proof_failed");
    // Taken at the next try, the same bytes land, and the strike follows.
    *chain.refuses.lock().unwrap() = false;
    prover.failing.clear();
    prover.sent_at.clear();
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert_eq!(chain.sent()[1].hash, sent.hash, "the kept commitment is sent again, not another");
    prover.advance(&chain, &chain.now()).await.unwrap();
    let all = chain.sent();
    assert_eq!(all.len(), 3, "then the strike");
    assert!(strikeCall::abi_decode(&all[2].input).is_ok());
}

#[tokio::test(start_paused = true)]
async fn a_kept_commitment_whose_nonce_another_used_pages_and_is_signed_again_at_a_fresh_nonce() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let chain = Fake::default();
    *chain.lands.lock().unwrap() = false;
    let mut prover = prover(&scratch_dir("watch-prove-consumed"));
    prover.consider(&chain, &chain.now(), (2, 10), &[checkpoint(2, 10, 9), head(2, 10, 1)]).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert_eq!(chain.sent()[0].nonce, 0);
    // Another sender of the account used nonce 0: the block that used it holds no commitment.
    *chain.used.lock().unwrap() = 1;
    prover.advance(&chain, &chain.now()).await.unwrap();
    let paged = alerts.try_recv().expect("a used nonce that committed nothing pages");
    assert!(paged["message"].contains("committed nothing"), "{paged:?}");
    assert!(matches!(prover.proofs.epochs[&2].proof.as_ref().unwrap().stage, Stage::Planned));
    *chain.lands.lock().unwrap() = true;
    prover.failing.clear();
    prover.advance(&chain, &chain.now()).await.unwrap();
    let fresh = chain.sent().into_iter().filter(|tx| tx.nonce == 1).collect::<Vec<_>>();
    assert_eq!(fresh.len(), 1, "the commitment is signed again at nonce 1");
    assert_eq!(fresh[0].input, chain.sent()[0].input);
}

#[tokio::test(start_paused = true)]
async fn a_transaction_that_waits_too_long_is_signed_again_at_its_nonce_with_higher_fees_and_pages() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let chain = Fake::default();
    *chain.lands.lock().unwrap() = false;
    let mut prover = prover(&scratch_dir("watch-prove-stuck"));
    prover.consider(&chain, &chain.now(), (2, 10), &[checkpoint(2, 10, 9), head(2, 10, 1)]).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    let first = chain.sent()[0].clone();
    tokio::time::advance(STUCK_AFTER + RESEND_AFTER).await;
    prover.advance(&chain, &chain.now()).await.unwrap();
    let replacement = chain.sent().last().cloned().unwrap();
    assert_ne!(replacement.hash, first.hash);
    assert_eq!((replacement.nonce, replacement.input.clone()), (first.nonce, first.input.clone()));
    assert!(
        replacement.max_fee > first.max_fee + first.max_fee / 10,
        "more than a tenth higher, as a provider takes a replacement: {} after {}",
        replacement.max_fee,
        first.max_fee
    );
    let Some(Stage::Committing { sent }) = prover.proofs.epochs[&2].proof.as_ref().map(|proof| proof.stage.clone())
    else {
        panic!("the replacement is kept")
    };
    assert_eq!((sent.hash, sent.superseded.clone()), (replacement.hash, vec![first.hash]));
    let paged = alerts.try_recv().expect("a transaction that waits too long pages");
    assert_eq!(paged["alert"], "watch_proof_failed");
    // The replaced transaction landing is the commitment's landing.
    chain.land(&first);
    *chain.lands.lock().unwrap() = true;
    prover.failing.clear();
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert!(matches!(chain.sent().last(), Some(tx) if strikeCall::abi_decode(&tx.input).is_ok()), "then the strike");
}

#[tokio::test(start_paused = true)]
async fn a_stuck_transaction_the_account_cannot_pay_more_for_is_kept_and_sent_again_until_a_top_up() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let chain = Fake::default();
    *chain.lands.lock().unwrap() = false;
    let mut prover = prover(&scratch_dir("watch-prove-unaffordable"));
    prover.consider(&chain, &chain.now(), (2, 10), &[checkpoint(2, 10, 9), head(2, 10, 1)]).await.unwrap();
    prover.advance(&chain, &chain.now()).await.unwrap();
    let first = chain.sent()[0].clone();
    // The account holds less than the kept commitment's gas limit at a higher fee cap.
    *chain.balance.lock().unwrap() = U256::from(first.max_fee) * U256::from(COMMIT_GAS);
    tokio::time::advance(STUCK_AFTER + RESEND_AFTER).await;
    prover.advance(&chain, &chain.now()).await.unwrap();
    assert!(chain.sent().iter().all(|tx| tx.hash == first.hash), "no replacement past what the balance pays");
    let paged = alerts.try_recv().expect("a transaction the account cannot pay more for pages");
    assert!(paged["message"].contains("cannot pay"), "{paged:?}");
    // The kept one is sent again meanwhile.
    prover.failing.clear();
    let before = chain.sent().len();
    tokio::time::advance(RESEND_AFTER).await;
    prover.advance(&chain, &chain.now()).await.unwrap();
    let sent = chain.sent();
    assert_eq!(sent.len(), before + 1, "sent again");
    assert_eq!(sent.last().map(|tx| &tx.raw), Some(&first.raw), "the same bytes go again");
    // Topped up, the next replacement is signed and sent.
    *chain.balance.lock().unwrap() = U256::from(10u64).pow(U256::from(18u64));
    prover.failing.clear();
    tokio::time::advance(STUCK_AFTER).await;
    prover.advance(&chain, &chain.now()).await.unwrap();
    let replacement = chain.sent().last().cloned().unwrap();
    assert!(replacement.hash != first.hash && replacement.nonce == first.nonce, "a replacement at its nonce");
}

#[tokio::test(start_paused = true)]
async fn progress_that_cannot_be_kept_stops_the_prover_rather_than_send_what_it_has_not_kept() {
    let dir = scratch_dir("watch-prove-unsaved");
    let chain = Fake::default();
    let mut prover = prover(&dir);
    std::fs::create_dir_all(dir.join("proofs.json")).unwrap();
    let refused = prover.consider(&chain, &chain.now(), (2, 10), &[checkpoint(2, 10, 9), head(2, 10, 1)]).await;
    let error = refused.expect_err("a progress file that cannot be written stops the watcher");
    assert!(error.is::<ProgressUnsaved>(), "{error:#}");
    // So does one that cannot be written as the planned proof moves on, before its transaction is sent.
    assert!(prover.proofs.epochs[&2].proof.is_some());
    let error = prover.advance(&chain, &chain.now()).await.expect_err("the watcher stops rather than page");
    assert!(error.is::<ProgressUnsaved>(), "{error:#}");
    assert!(chain.sent().is_empty(), "nothing is sent that is not kept");
}

#[test]
fn the_submitting_account_may_not_be_a_key_of_the_deployments_nor_the_progress_another_vaults() {
    let dir = scratch_dir("watch-prove-refused");
    let key = Account::from_key(k256::ecdsa::SigningKey::from_slice(&[0x55; 32]).unwrap(), 1);
    let refused = Prover::open(&section(&dir), (31_337, VAULT, Address::ZERO), (100, 0), &dir, &[key.address]);
    let message = format!("{:#}", refused.err().expect("refused"));
    assert!(message.contains("a key of the deployment's"), "{message}");
    let kept = Proofs { chain_id: 31_337, vault: OTHER, ..Proofs::default() };
    ProofsFile::in_dir(&dir).save(&kept).unwrap();
    let refused = Prover::open(&section(&dir), (31_337, VAULT, Address::ZERO), (100, 0), &dir, &[]);
    let message = format!("{:#}", refused.err().expect("refused"));
    assert!(message.contains("move it aside"), "a progress file kept for another vault is not overwritten: {message}");
}

#[tokio::test(start_paused = true)]
async fn another_key_is_refused_while_a_transaction_the_first_signed_is_kept_and_taken_once_none_is() {
    let dir = scratch_dir("watch-prove-account");
    let chain = Fake::default();
    *chain.lands.lock().unwrap() = false;
    let mut first = prover(&dir);
    first.consider(&chain, &chain.now(), (2, 10), &[checkpoint(2, 10, 9), head(2, 10, 1)]).await.unwrap();
    first.advance(&chain, &chain.now()).await.unwrap();
    let signed_by = first.account.address;
    drop(first);
    let other = section(&dir);
    std::fs::write(&other.key_file, format!("0x{}", "66".repeat(32))).unwrap();
    let refused = Prover::open(&other, (31_337, VAULT, Address::ZERO), (100, 0), &dir, &[]);
    let message = format!("{:#}", refused.err().expect("refused while the first key's commitment is kept"));
    assert!(message.contains(&format!("{signed_by}")) && message.contains("restore"), "{message}");
    // With nothing kept, another key takes over.
    let kept = Proofs { chain_id: 31_337, vault: VAULT, account: Some(signed_by), ..Proofs::default() };
    ProofsFile::in_dir(&dir).save(&kept).unwrap();
    let opened = Prover::open(&other, (31_337, VAULT, Address::ZERO), (100, 0), &dir, &[]).expect("nothing is kept");
    assert_ne!(opened.account.address, signed_by);
}

#[tokio::test(start_paused = true)]
async fn a_start_pages_again_a_strike_an_earlier_run_paged_until_its_block_is_final() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let mut submitted =
        move || std::iter::from_fn(|| alerts.try_recv().ok()).find(|page| page["alert"] == "watch_proof_submitted");
    let dir = scratch_dir("watch-prove-repage");
    let chain = Fake::default();
    *chain.lag.lock().unwrap() = None;
    let mut first = prover(&dir);
    first.consider(&chain, &chain.now(), (2, 10), &[checkpoint(2, 10, 9), head(2, 10, 1)]).await.unwrap();
    first.advance(&chain, &chain.now()).await.unwrap();
    let transaction = submitted().expect("the strike pages")["transaction"].clone();
    drop(first);

    // The first page may have been lost with the process, so a start sends it again while the strike is not final.
    let mut restarted = prover(&dir);
    let again = submitted().expect("a start pages the strike again");
    assert_eq!(again["transaction"], transaction, "{again:?}");
    *chain.lag.lock().unwrap() = Some(0);
    restarted.advance(&chain, &chain.now()).await.unwrap();
    assert!(restarted.proofs.epochs[&2].proof.is_none(), "final, the proof is let go");
    drop(restarted);
    let _ = prover(&dir);
    assert!(submitted().is_none(), "a start pages no strike that is final");
}
