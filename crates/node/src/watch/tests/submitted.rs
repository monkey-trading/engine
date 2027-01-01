//! What the watcher finds of an answer or frame submitted over HTTPS: the checks a line of the client's file passes,
//! and no more reads of the chain than the route can bear. The vault's signer of an epoch is read once, an ML-DSA half
//! is checked by the verifier once, the poll that reads the appended line asks about neither again, and nothing is
//! read past the minute's budget.

use std::sync::atomic::Ordering;
use std::time::Instant;

use super::client_checks::record;
use super::poll::{config, ticks, watcher};
use super::prove::{Proving, observed, prover};
use crate::tee::EnclaveKey;
use crate::test_support::scratch_dir;
use crate::watch::client::ClientRecord;
use crate::watch::prove::artefact::Signed;
use crate::watch::submit::limits::Window;
use crate::watch::submit::{Check, Route, Verdict};

fn signed(line: &str) -> Signed {
    serde_json::from_str::<ClientRecord>(line).unwrap().signed()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_submission_reads_the_chain_for_an_epoch_once_and_a_flood_is_told_to_wait() {
    let (operator, dir) = (scratch_dir("watch-submitted-operator"), scratch_dir("watch-submitted-data"));
    ticks(&operator, 2).await;
    let cfg = config(&dir);
    let watcher = watcher(&cfg, &operator, Proving::new(observed(None), true), 0);
    let mut checker = prover(&cfg);
    let (key, other) = (EnclaveKey::test_key(), EnclaveKey::generate());
    // The signer's read is one call, and an ML-DSA half's check up to three: seven calls are two checks and a signer.
    let mut reads = Window::new(7);
    let (now, at) = (observed(None), Instant::now());
    let reads_so_far = || watcher.chain.reads.load(Ordering::Relaxed);

    // The first answer of epoch 1 reads the vault's signer of the epoch and has the verifier check its ML-DSA half.
    let first = signed(&record(&key, "answer", 50, [0xa1; 32], true));
    let before = reads_so_far();
    assert_eq!(checker.submitted(&watcher.chain, &now, &first, (&mut reads, None), at).await, Verdict::Verified);
    assert!(reads_so_far() - before > 0, "it needed the chain");

    // A frame of the same epoch with no ML-DSA half reads nothing: the epoch's signer is kept.
    let frame = signed(&record(&key, "frame", 51, [0xa2; 32], false));
    let before = reads_so_far();
    assert_eq!(checker.submitted(&watcher.chain, &now, &frame, (&mut reads, None), at).await, Verdict::Verified);
    assert_eq!(reads_so_far(), before, "the epoch's signer is kept");

    // An ECDSA half another key made is refused with no read, however many are sent.
    let forged = signed(&record(&other, "answer", 52, [0xa3; 32], true));
    for _ in 0..20 {
        let verdict = checker.submitted(&watcher.chain, &now, &forged, (&mut reads, None), at).await;
        assert!(matches!(verdict, Verdict::Invalid(why) if why.contains("ECDSA")), "{verdict:?}");
    }
    assert_eq!(reads_so_far(), before, "a forgery costs the watcher no read");

    // A second genuine answer's ML-DSA half is a read; the same one again is not; and the poll that reads the line the
    // route appended finds it accepted and asks the verifier nothing.
    let again = signed(&record(&key, "answer", 53, [0xa4; 32], true));
    let before = reads_so_far();
    assert_eq!(checker.submitted(&watcher.chain, &now, &again, (&mut reads, None), at).await, Verdict::Verified);
    let spent = reads_so_far() - before;
    assert!(spent > 0 && spent <= 3, "{spent} calls");
    assert_eq!(checker.submitted(&watcher.chain, &now, &again, (&mut reads, None), at).await, Verdict::Verified);
    assert!(checker.verifies(&watcher.chain, &now, &again).await.unwrap(), "the poll takes the line");
    assert_eq!(reads_so_far() - before, spent, "the same half is not read twice, by the route or the poll");

    // The budget is spent: a new half waits, with no read, and a frame does not.
    let third = signed(&record(&key, "answer", 54, [0xa5; 32], true));
    let before = reads_so_far();
    let verdict = checker.submitted(&watcher.chain, &now, &third, (&mut reads, None), at).await;
    assert!(matches!(verdict, Verdict::Unavailable(_)), "{verdict:?}");
    assert_eq!(reads_so_far(), before, "a spent budget reads nothing");
    let frame = signed(&record(&key, "frame", 55, [0xa6; 32], false));
    assert_eq!(checker.submitted(&watcher.chain, &now, &frame, (&mut reads, None), at).await, Verdict::Verified);

    // A chain that cannot be read leaves the answer for later. An epoch of zero never verifies, and one past the
    // vault's at the last read may begin before the next.
    let mut fresh = prover(&cfg);
    watcher.chain.unreadable.store(true, Ordering::Relaxed);
    let verdict = fresh.submitted(&watcher.chain, &now, &first, (&mut Window::new(7), None), at).await;
    assert!(matches!(verdict, Verdict::Unavailable(_)), "{verdict:?}");
    let mut future = serde_json::from_str::<ClientRecord>(&record(&key, "answer", 56, [0xa7; 32], true)).unwrap();
    future.epoch = now.epoch + 1;
    let verdict = fresh.submitted(&watcher.chain, &now, &future.signed(), (&mut Window::new(7), None), at).await;
    assert!(matches!(verdict, Verdict::Unavailable(_)), "a later epoch may have begun: {verdict:?}");
    future.epoch = 0;
    let verdict = fresh.submitted(&watcher.chain, &now, &future.signed(), (&mut Window::new(7), None), at).await;
    assert!(matches!(verdict, Verdict::Invalid(_)), "epoch zero: {verdict:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rejected_ml_dsa_half_is_not_asked_about_again() {
    let (operator, dir) = (scratch_dir("watch-rejected-operator"), scratch_dir("watch-rejected-data"));
    ticks(&operator, 2).await;
    let cfg = config(&dir);
    let watcher = watcher(&cfg, &operator, Proving::new(observed(None), true), 0);
    let mut checker = prover(&cfg);
    let key = EnclaveKey::test_key();
    let (now, at) = (observed(None), Instant::now());
    let mut reads = Window::new(100);
    watcher.chain.pq_rejects.store(true, Ordering::Relaxed);
    let answer = signed(&record(&key, "answer", 60, [0xb1; 32], true));
    let verdict = checker.submitted(&watcher.chain, &now, &answer, (&mut reads, None), at).await;
    assert!(matches!(verdict, Verdict::Invalid(why) if why.contains("ML-DSA")), "{verdict:?}");
    let before = watcher.chain.reads.load(Ordering::Relaxed);
    for _ in 0..10 {
        checker.submitted(&watcher.chain, &now, &answer, (&mut reads, None), at).await;
    }
    assert_eq!(watcher.chain.reads.load(Ordering::Relaxed), before, "the rejection is remembered");
    // A rejection is trusted for ten minutes, because the vault's owner may replace the verifier.
    let later = at + std::time::Duration::from_secs(601);
    watcher.chain.pq_rejects.store(false, Ordering::Relaxed);
    let verdict = checker.submitted(&watcher.chain, &now, &answer, (&mut reads, None), later).await;
    assert_eq!(verdict, Verdict::Verified, "asked again after ten minutes");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_poll_answers_a_few_submissions_skips_the_abandoned_and_stops_when_the_chain_cannot_be_read() {
    let (operator, dir) = (scratch_dir("watch-route-operator"), scratch_dir("watch-route-data"));
    ticks(&operator, 2).await;
    let cfg = config(&dir);
    let mut watcher = watcher(&cfg, &operator, Proving::new(observed(None), true), 0);
    let mut checker = prover(&cfg);
    let key = EnclaveKey::test_key();
    let now = observed(None);
    let (sender, received) = tokio::sync::mpsc::channel(64);
    let mut route = Route::from_parts(Some(received), 1_000, None, None);
    let send = |seq: u64, kind: &str| {
        let (reply, verdict) = tokio::sync::oneshot::channel();
        let signed = signed(&record(&key, kind, seq, [seq as u8; 32], false));
        sender.try_send(Check { signed, reply, span: tracing::Span::none() }).unwrap();
        verdict
    };

    // A record held in the file of kept answers is known and costs no read. One whose route has gone is dropped.
    let held = signed(&record(&key, "frame", 70, [70; 32], false));
    watcher.answers.keep(held);
    let known = send(70, "frame");
    drop(send(71, "frame"));
    let before = watcher.chain.reads.load(Ordering::Relaxed);
    route.serve((&mut checker, &watcher.chain, Some(&now)), &watcher.answers, None).await;
    assert_eq!(known.await.unwrap(), Verdict::Known);
    assert_eq!(watcher.chain.reads.load(Ordering::Relaxed), before, "neither costs a read");

    // A record that waits for its write is not stored yet, so its submission is checked and appended too.
    let evidence = dir.join("evidence/answers.jsonl");
    watcher.answers.fail_writes(&evidence, "");
    watcher.answers.keep(signed(&record(&key, "frame", 72, [72; 32], false)));
    assert!(watcher.answers.writing(), "the record waits for its write");
    let pending = send(72, "frame");
    route.serve((&mut checker, &watcher.chain, Some(&now)), &watcher.answers, None).await;
    assert_eq!(pending.await.unwrap(), Verdict::Verified, "not Known, as a crash would lose it");

    // A poll answers eight submissions at most, so a long queue does not hold up its proving.
    let waiting: Vec<_> = (80..92).map(|seq| send(seq, "frame")).collect();
    route.serve((&mut checker, &watcher.chain, Some(&now)), &watcher.answers, None).await;
    let answered =
        waiting.into_iter().map(|mut verdict| verdict.try_recv().is_ok()).filter(|answered| *answered).count();
    assert_eq!(answered, 8, "eight a poll");
    route.serve((&mut checker, &watcher.chain, Some(&now)), &watcher.answers, None).await;

    // Once the chain cannot be read, the rest wait for the next poll.
    let mut fresh = prover(&cfg);
    watcher.chain.unreadable.store(true, Ordering::Relaxed);
    let first = send(100, "frame");
    let second = send(101, "frame");
    route.serve((&mut fresh, &watcher.chain, Some(&now)), &watcher.answers, None).await;
    assert!(matches!(first.await.unwrap(), Verdict::Unavailable(_)));
    let mut second = second;
    assert!(second.try_recv().is_err(), "the second is left for the next poll");
    watcher.chain.unreadable.store(false, Ordering::Relaxed);
    route.serve((&mut fresh, &watcher.chain, Some(&now)), &watcher.answers, None).await;
    assert_eq!(second.await.unwrap(), Verdict::Verified);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_epoch_that_has_not_begun_at_the_finalized_block_costs_one_call_until_a_later_block_is_final() {
    let (operator, dir) = (scratch_dir("watch-unbegun-operator"), scratch_dir("watch-unbegun-data"));
    ticks(&operator, 2).await;
    let cfg = config(&dir);
    // The vault began epoch 1 at block 1,995: after the finalized block, 1,990, and before the agreed one, 2,000.
    let observed = crate::custody::Observed { finalized: Some(super::poll::block(1_990)), ..observed(None) };
    let watcher = watcher(&cfg, &operator, Proving { begun_at: 1_995, ..Proving::new(observed, true) }, 0);
    let mut checker = prover(&cfg);
    let key = EnclaveKey::test_key();
    let (at, mut reads) = (Instant::now(), Window::new(100));
    let answer = signed(&record(&key, "frame", 90, [0x90; 32], false));
    let before = watcher.chain.reads.load(Ordering::Relaxed);
    let verdict = checker.submitted(&watcher.chain, &observed, &answer, (&mut reads, None), at).await;
    assert!(matches!(verdict, Verdict::Unavailable(why) if why.contains("not begun")), "{verdict:?}");
    let first = watcher.chain.reads.load(Ordering::Relaxed) - before;
    assert_eq!(first, 1, "one call to learn it");
    for _ in 0..20 {
        checker.submitted(&watcher.chain, &observed, &answer, (&mut reads, None), at).await;
    }
    assert_eq!(watcher.chain.reads.load(Ordering::Relaxed) - before, 1, "no more calls at that finalized block");
    // A later finalized block, after the epoch began, reads again and finds the signer.
    let later = crate::custody::Observed { finalized: Some(super::poll::block(2_000)), ..observed };
    let verdict = checker.submitted(&watcher.chain, &later, &answer, (&mut reads, None), at).await;
    assert_eq!(verdict, Verdict::Verified);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_operators_attested_key_checks_a_signature_without_the_verifier() {
    let (operator, dir) = (scratch_dir("watch-attested-operator"), scratch_dir("watch-attested-data"));
    ticks(&operator, 2).await;
    let cfg = config(&dir);
    let key = EnclaveKey::test_key();
    let attested = key.pq_public_key().clone();
    let id = alloy::primitives::B256::from(attested.key_id());
    let chain = Proving { pq_key_id: Some(id), ..Proving::new(observed(None), true) };
    let watcher = watcher(&cfg, &operator, chain, 0);
    let mut checker = prover(&cfg);
    let (now, at, mut reads) = (observed(None), Instant::now(), Window::new(100));
    let before = watcher.chain.reads.load(Ordering::Relaxed);
    let genuine = signed(&record(&key, "answer", 120, [0x20; 32], true));
    let verdict = checker.submitted(&watcher.chain, &now, &genuine, (&mut reads, Some(&attested)), at).await;
    assert_eq!(verdict, Verdict::Verified);
    // The signer and the key id, and no call of the verifier or its address.
    assert_eq!(watcher.chain.reads.load(Ordering::Relaxed) - before, 2);
    // A forged ML-DSA half is rejected locally, and the key id is stored, so it costs no call.
    let other = EnclaveKey::generate();
    let forged = serde_json::from_str::<ClientRecord>(&record(&key, "answer", 121, [0x21; 32], true)).unwrap();
    let foreign = serde_json::from_str::<ClientRecord>(&record(&other, "answer", 121, [0x21; 32], true)).unwrap();
    let mut mixed = forged;
    mixed.pq_signature = foreign.pq_signature;
    let before = watcher.chain.reads.load(Ordering::Relaxed);
    let verdict = checker.submitted(&watcher.chain, &now, &mixed.signed(), (&mut reads, Some(&attested)), at).await;
    assert!(matches!(verdict, Verdict::Invalid(why) if why.contains("ML-DSA")), "{verdict:?}");
    assert_eq!(watcher.chain.reads.load(Ordering::Relaxed), before, "no call at all");
    // A key the vault does not record for the epoch falls back to the verifier.
    let stranger = EnclaveKey::generate().pq_public_key().clone();
    let again = signed(&record(&key, "answer", 122, [0x22; 32], true));
    let before = watcher.chain.reads.load(Ordering::Relaxed);
    let verdict = checker.submitted(&watcher.chain, &now, &again, (&mut reads, Some(&stranger)), at).await;
    assert_eq!(verdict, Verdict::Verified);
    assert!(watcher.chain.reads.load(Ordering::Relaxed) - before >= 2, "the verifier was asked");
}
