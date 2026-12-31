//! These tests cover the challenger's stored transactions. They check:
//!
//! - that a transaction that cannot be saved stops the poll before it is sent;
//! - that a transaction that holds the others back is replaced by a transfer of nothing once its challenge does not
//!   stand;
//! - that such a transaction is signed again at higher fees once the chain's gas price passes its fee cap, while the
//!   balance pays;
//! - that a transaction signed again has the same call, and so the same rule set and bond;
//! - that a send that every provider rejects is paged, and so is a hold that lasts;
//! - that a challenge whose broadcast went unanswered is counted once a search finds one that the watcher opened,
//!   also after its nonce was released while no receipt could be read;
//! - that a stored challenge is sent again only while its quote would be challenged at that time, and waits, logged
//!   once, while every other check passes and the copy alone cannot say;
//! - that a stored challenge past its checkpoint's challenge window gives its nonce to a transfer;
//! - that a nonce below the stored ones that nothing holds is filled, once, even while the nonce reads fail, and that
//!   a nonce a stored transaction holds is not filled;
//! - that a start rejects what another deployment stored.

use std::time::Duration;

use super::*;
use crate::test_support::capture_alerts_and_resolutions;
use crate::watch::prove::account::Account as Signer;
use crate::watch::quotes::nonces::{Kind, RESEND_MS, Unsaved};

/// Returns the challenger's address.
fn challenger() -> Address {
    Signer::from_key(SigningKey::from_slice(&KEY).unwrap(), 31_337).address
}

/// Returns the check in `dir` with a challenger, on a clock that the test moves on.
fn clocked(dir: &Path) -> (Checker, Arc<TestClock>) {
    let clock = Arc::new(TestClock::at(TS + 40_000));
    let sources = Sources::open(&SourcesSection::default()).unwrap();
    (checker_clocked(dir, true, sources, clock.clone()), clock)
}

/// Returns the number of challenges counted for BTC.
fn counted(checker: &Checker) -> u64 {
    checker.metrics.challenges.get_or_create(&MarketLabel { market: BTC }).get()
}

#[tokio::test]
async fn an_approval_that_cannot_be_kept_stops_the_poll_before_it_goes_out_and_goes_at_a_later_one() {
    let dir = data_dir("watch-quotes-kept-unsaved");
    let fake = Fake::holding(&[5]);
    *fake.allowance.lock().unwrap() = U256::ZERO;
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    // The file through which the stored transactions are written cannot be made.
    std::fs::create_dir(dir.join("nonces.json.tmp")).unwrap();
    let agreed = [((5, root(5)), Judgment::Agrees { prefix: prefix(5) })];
    let error = poll_result(&mut checker, &fake, NOW, &agreed).await.expect_err("the save fails");
    assert!(error.is::<Unsaved>(), "{error:#}");
    assert!(fake.sent.lock().unwrap().is_empty(), "nothing went out");
    assert!(checker.nonces.kept().is_empty(), "nor is anything kept in memory");
    assert_eq!(checker.suspects.len(), 1, "the suspect is kept as it was");
    std::fs::remove_dir(dir.join("nonces.json.tmp")).unwrap();
    poll(&mut checker, &fake, &[5]).await;
    let sent: Vec<(Address, u64)> = fake.sent.lock().unwrap().iter().map(|(to, nonce, _)| (*to, *nonce)).collect();
    assert_eq!(sent, [(USDC, 0), (VOTE, 1)], "the approval at the nonce nothing took, then the challenge");
}

#[tokio::test]
async fn a_kept_challenge_the_latest_block_no_longer_bears_out_gives_its_nonce_to_a_transfer_of_nothing() {
    let dir = data_dir("watch-quotes-kept-transfer");
    let fake = Fake::holding(&[5]);
    *fake.drops.lock().unwrap() = true;
    let (mut checker, clock) = clocked(&dir);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    let challenge = checker.nonces.kept()[0].sent.hash;
    // Rule set 2 is current at the latest block when the stored challenge is due to be sent again.
    *fake.drops.lock().unwrap() = false;
    *fake.latest_rules.lock().unwrap() = Some(2);
    clock.advance(Duration::from_millis(RESEND_MS as u64));
    poll(&mut checker, &fake, &[]).await;
    assert!(fake.challenged().is_empty(), "the challenge does not go out again");
    let (to, nonce, input) = fake.sent.lock().unwrap().last().cloned().expect("the transfer went out");
    assert_eq!((to, nonce, input.len()), (challenger(), 0, 0), "a transfer of nothing to itself at the nonce");
    let kept = Nonces::open(&dir, (31_337, VAULT)).unwrap().kept().to_vec();
    assert_eq!(kept.len(), 1);
    assert_eq!(
        (kept[0].kind, &kept[0].sent.superseded, &kept[0].challenges),
        (Kind::Transfer, &vec![challenge], &vec![challenge])
    );
}

#[tokio::test]
async fn a_kept_transaction_whose_fee_cap_the_gas_price_passes_is_signed_again_higher_while_the_balance_pays() {
    let dir = data_dir("watch-quotes-kept-repriced");
    let fake = Fake::holding(&[5]);
    *fake.drops.lock().unwrap() = true;
    let (mut checker, clock) = clocked(&dir);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    let first = checker.nonces.kept()[0].sent.clone();
    assert_eq!(Signer::gas_of(&first).unwrap().max_fee, 21, "twice the gas price of 10, and its priority fee");
    *fake.fees.lock().unwrap() = (100, 1);
    // A balance that pays for no higher fees sends the transaction again as it is.
    *fake.balance.lock().unwrap() = U256::from(1);
    clock.advance(Duration::from_millis(RESEND_MS as u64));
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(checker.nonces.kept()[0].sent, first);
    *fake.balance.lock().unwrap() = U256::from(10).pow(U256::from(18));
    clock.advance(Duration::from_millis(RESEND_MS as u64));
    poll(&mut checker, &fake, &[]).await;
    let kept = Nonces::open(&dir, (31_337, VAULT)).unwrap().kept()[0].clone();
    let gas = Signer::gas_of(&kept.sent).unwrap();
    assert_eq!((kept.sent.nonce, gas.max_fee, gas.priority), (0, 201, 2), "at its nonce, at the chain's fees");
    let (to, input) = Signer::call_of(&kept.sent).expect("a call");
    assert_eq!(
        (kept.kind, kept.sent.superseded, kept.challenges),
        (Kind::Challenge, vec![first.hash], vec![first.hash, kept.sent.hash])
    );
    assert_eq!(Some((to, input.clone())), Signer::call_of(&first), "its call unchanged");
    let call = challengeCall::abi_decode(&input).unwrap();
    assert_eq!((call.expectedRules, call.maxBond), (U256::from(1), U256::from(BOND)), "the rule set and bond it named");
}

#[tokio::test]
async fn a_kept_transaction_every_provider_refuses_is_paged_and_its_hold_once_it_lasts_across_a_restart() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-kept-refused");
    let fake = Fake::holding(&[5]);
    *fake.drops.lock().unwrap() = true;
    let (mut checker, clock) = clocked(&dir);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    *fake.drops.lock().unwrap() = false;
    *fake.refuses_broadcast.lock().unwrap() = Some("insufficient funds for gas * price + value".into());
    clock.advance(Duration::from_millis(RESEND_MS as u64));
    while alerts.try_recv().is_ok() {}
    poll_at(&mut checker, &fake, NOW + 30, &[]).await;
    poll_at(&mut checker, &fake, NOW + 31, &[]).await;
    let refused: Vec<String> = std::iter::from_fn(|| alerts.try_recv().ok())
        .filter(|alert| alert["alert"] == "watch_quote_challenge_refused")
        .map(|alert| alert["message"].clone())
        .collect();
    assert_eq!(refused.len(), 2, "at every poll while it lasts: {refused:?}");
    assert!(refused.iter().all(|message| message.contains("insufficient funds")), "{refused:?}");
    poll_at(&mut checker, &fake, NOW + 600, &[]).await;
    let held = |alerts: &mut tokio::sync::mpsc::UnboundedReceiver<crate::test_support::Alert>| {
        std::iter::from_fn(|| alerts.try_recv().ok())
            .filter(|alert| alert["alert"] == "watch_quote_challenger_held")
            .map(|alert| alert["message"].clone())
            .collect::<Vec<_>>()
    };
    let raised = held(&mut alerts);
    assert!(raised.len() == 1 && raised[0].contains("nonce 0") && raised[0].contains("600 s"), "{raised:?}");
    // A restart raises both alerts again from what it stored, and resolves neither.
    while resolutions.try_recv().is_ok() {}
    drop(checker);
    let (mut again, clock) = clocked(&dir);
    poll_at(&mut again, &fake, NOW + 601, &[]).await;
    let ended: Vec<String> =
        std::iter::from_fn(|| resolutions.try_recv().ok()).map(|alert| alert["alert_resolved"].clone()).collect();
    assert!(!ended.iter().any(|name| name.starts_with("watch_quote_challenge")), "neither resolved: {ended:?}");
    let names: Vec<String> =
        std::iter::from_fn(|| alerts.try_recv().ok()).map(|alert| alert["alert"].clone()).collect();
    assert!(names.contains(&"watch_quote_challenge_refused".to_owned()), "{names:?}");
    assert!(names.contains(&"watch_quote_challenger_held".to_owned()), "{names:?}");
    // Once the providers take the transaction and the chain passes its nonce, both alerts resolve.
    *fake.refuses_broadcast.lock().unwrap() = None;
    clock.advance(Duration::from_millis(RESEND_MS as u64));
    poll_at(&mut again, &fake, NOW + 603, &[]).await;
    poll_at(&mut again, &fake, NOW + 604, &[]).await;
    let resolved: Vec<String> =
        std::iter::from_fn(|| resolutions.try_recv().ok()).map(|alert| alert["alert_resolved"].clone()).collect();
    assert!(resolved.contains(&"watch_quote_challenger_held".to_owned()), "{resolved:?}");
    assert!(resolved.contains(&"watch_quote_challenge_refused".to_owned()), "{resolved:?}");
    assert!(again.nonces.kept().is_empty());
}

#[tokio::test]
async fn a_challenge_whose_broadcast_went_unanswered_is_counted_once_a_search_finds_it() {
    let dir = data_dir("watch-quotes-kept-found");
    let fake = Fake::holding(&[5]);
    // A provider takes the broadcast without answering, and the agreed block is behind its landing.
    (*fake.broadcast_fails.lock().unwrap(), *fake.unmined.lock().unwrap()) = (true, true);
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    assert_eq!((fake.challenged(), counted(&checker)), (vec![3], 0));
    *fake.broadcast_fails.lock().unwrap() = false;
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(counted(&checker), 1, "the search finds challenge 1, opened after the count kept before it");
    *fake.unmined.lock().unwrap() = false;
    poll(&mut checker, &fake, &[]).await;
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(counted(&checker), 1, "and it is counted once, though its receipt shows it once its nonce is passed");
}

#[tokio::test]
async fn a_challenge_released_while_its_receipt_cannot_be_read_is_counted_once_a_search_finds_it() {
    let dir = data_dir("watch-quotes-kept-released-found");
    let fake = Fake::holding(&[5]);
    // A provider takes the broadcast without answering, and the challenge lands.
    *fake.broadcast_fails.lock().unwrap() = true;
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    assert_eq!((fake.challenged(), counted(&checker)), (vec![3], 0));
    // The agreed block passes the challenge's nonce while no receipt can be read, so it is released uncounted.
    *fake.broadcast_fails.lock().unwrap() = false;
    *fake.receipts_fail.lock().unwrap() = true;
    poll(&mut checker, &fake, &[]).await;
    assert!(checker.nonces.kept().is_empty(), "released");
    assert_eq!(counted(&checker), 1, "the search finds the watcher's challenge and counts it");
    *fake.receipts_fail.lock().unwrap() = false;
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(counted(&checker), 1, "counted once, though its receipt reads at a later poll");
    assert!(checker.nonces.uncounted().is_empty(), "its count settled");
}

#[tokio::test]
async fn a_start_refuses_transactions_kept_for_another_deployment() {
    let dir = data_dir("watch-quotes-kept-deployment");
    let fake = Fake::holding(&[5]);
    *fake.drops.lock().unwrap() = true;
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    assert_eq!(Nonces::open(&dir, (31_337, VAULT)).unwrap().kept().len(), 1);
    for other in [(1, VAULT), (31_337, Address::repeat_byte(0x12))] {
        let refused = Nonces::open(&dir, other).err().expect("refused").to_string();
        assert!(refused.contains("nonces.json keeps the quote challenger's transactions"), "{refused}");
        assert!(refused.contains("once that chain has passed them, move it aside"), "{refused}");
    }
    // A file that another deployment stored with no transaction in it holds nothing, and is taken over.
    let empty = data_dir("watch-quotes-kept-deployment-empty");
    std::fs::write(
        empty.join("nonces.json"),
        r#"{"chain_id":1,"vault":"0x1111111111111111111111111111111111111111","account":null,"sent":[]}"#,
    )
    .unwrap();
    assert!(Nonces::open(&empty, (31_337, VAULT)).unwrap().kept().is_empty());
}

/// Returns a stored challenge of the suspect at seq 3, in the checkpoint at seq 5, whose resend is due. No provider has
/// taken the challenge.
async fn kept_challenge(name: &str) -> (PathBuf, Fake, Checker, Arc<TestClock>) {
    let dir = data_dir(name);
    let fake = Fake::holding(&[5]);
    *fake.drops.lock().unwrap() = true;
    let (mut checker, clock) = clocked(&dir);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    assert_eq!(checker.nonces.kept()[0].kind, Kind::Challenge);
    *fake.drops.lock().unwrap() = false;
    clock.advance(Duration::from_millis(RESEND_MS as u64));
    (dir, fake, checker, clock)
}

/// Returns whether the challenger's stored transaction at nonce 0 is a transfer of nothing sent in place of the
/// challenge, and the challenge was not sent again.
fn transferred(fake: &Fake, checker: &Checker) -> bool {
    checker.nonces.kept()[0].kind == Kind::Transfer
        && fake.challenged().is_empty()
        && last_sent(fake) == Some((challenger(), 0, 0))
}

/// Returns the target, nonce and input length of the last transaction that `fake` was sent.
fn last_sent(fake: &Fake) -> Option<(Address, u64, usize)> {
    fake.sent.lock().unwrap().last().map(|(to, nonce, input)| (*to, *nonce, input.len()))
}

#[tokio::test]
async fn a_kept_challenge_paying_less_than_the_latest_bond_gives_its_nonce_to_a_transfer() {
    let (_dir, fake, mut checker, _clock) = kept_challenge("watch-quotes-kept-bond").await;
    // A lost challenge's settlement doubled the bond. The vote would therefore reject the stored challenge
    // (`BondAboveMax`).
    *fake.latest_bond.lock().unwrap() = Some(2 * BOND);
    poll(&mut checker, &fake, &[]).await;
    assert!(transferred(&fake, &checker));
}

#[tokio::test]
async fn a_kept_challenge_of_a_quote_reclassed_gives_its_nonce_to_a_transfer() {
    let (dir, fake, mut checker, _clock) = kept_challenge("watch-quotes-kept-reclassed").await;
    let quotes = QUOTES.iter().map(|(seq, mid)| prices(*seq, BTC, &[("coinbase", mid, TS, None)]));
    let entries: Vec<_> = std::iter::once(listing(1, BTC, AssetClass::Equity)).chain(quotes).collect();
    write_segment(&dir.join("copy"), 1, &entries);
    mark_checked(&dir.join("copy"));
    poll(&mut checker, &fake, &[]).await;
    assert!(!checker.suspects[0].progress.paged, "judged again under the share's tolerance");
    assert!(transferred(&fake, &checker));
}

#[tokio::test]
async fn a_kept_challenge_whose_checkpoint_the_judge_no_longer_agrees_gives_its_nonce_to_a_transfer() {
    let (_dir, fake, mut checker, _clock) = kept_challenge("watch-quotes-kept-uncovered").await;
    // Every provider rejects the transfer. That is no refusal of the quote's challenge, and the log and the hold report
    // it.
    *fake.refuses_broadcast.lock().unwrap() = Some("insufficient funds for gas * price + value".into());
    poll_judged(&mut checker, &fake, NOW, &[((5, root(5)), Judgment::Differs)]).await;
    assert_eq!(checker.suspects[0].progress.covered, None);
    let kept = &checker.nonces.kept()[0];
    assert_eq!(
        (kept.kind, kept.refused.is_some()),
        (Kind::Transfer, true),
        "the transfer kept, every provider refusing it"
    );
    assert!(!checker.suspects[0].progress.refused, "a transfer's refusal is no refusal of the challenge");
    assert!(fake.challenged().is_empty());
}

#[tokio::test]
async fn a_kept_challenge_whose_quote_a_replaced_copy_no_longer_holds_gives_its_nonce_to_a_transfer() {
    let dir = data_dir("watch-quotes-kept-copy");
    let fake = Fake::holding(&[5]);
    // The challenge is sent, and its landing is not known. Its suspect therefore waits to see it, and the copy is not
    // read again.
    let quiet = (&fake.receipts_fail, &fake.ignores, &fake.unmined);
    (*quiet.0.lock().unwrap(), *quiet.1.lock().unwrap(), *quiet.2.lock().unwrap()) = (true, true, true);
    let (mut checker, clock) = clocked(&dir);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    assert_eq!(checker.suspects[0].progress.landed, Some(NOW));
    let entries = [listing(1, BTC, AssetClass::Crypto), prices(3, BTC, &[]), prices(4, BTC, &[]), prices(7, BTC, &[])];
    write_segment(&dir.join("copy"), 1, &entries);
    mark_checked(&dir.join("copy"));
    clock.advance(Duration::from_millis(RESEND_MS as u64));
    poll(&mut checker, &fake, &[]).await;
    assert_eq!((checker.nonces.kept()[0].kind, last_sent(&fake)), (Kind::Transfer, Some((challenger(), 0, 0))));
    assert_eq!(fake.challenged(), [3], "the challenge went out once, and not again");
}

#[tokio::test]
async fn a_kept_challenge_waits_while_the_copy_cannot_say_its_quote_still_stands() {
    let (_guard, mut lines) = crate::test_support::capture_field("nonce");
    let (dir, fake, mut checker, clock) = kept_challenge("watch-quotes-kept-waits").await;
    std::fs::remove_file(dir.join("copy").join(crate::standby::backfill::CHECKED)).unwrap();
    poll(&mut checker, &fake, &[]).await;
    assert!(fake.sent.lock().unwrap().is_empty(), "neither sent again nor replaced");
    assert_eq!(checker.nonces.kept()[0].kind, Kind::Challenge);
    clock.advance(Duration::from_millis(RESEND_MS as u64));
    poll(&mut checker, &fake, &[]).await;
    let waits: Vec<String> = std::iter::from_fn(|| lines.try_recv().ok())
        .filter(|line| line["message"].starts_with("the challenger's kept challenge waits for the checked copy"))
        .map(|line| line["nonce"].clone())
        .collect();
    assert_eq!(waits, ["0"], "the wait logged once, with its nonce, over two resends");
}

#[tokio::test]
async fn a_kept_challenge_waiting_for_the_copy_gives_its_nonce_to_a_transfer_once_the_rule_set_changes() {
    let (dir, fake, mut checker, _clock) = kept_challenge("watch-quotes-kept-waits-rules").await;
    std::fs::remove_file(dir.join("copy").join(crate::standby::backfill::CHECKED)).unwrap();
    // Rule set 2 is current at the latest block while the copy cannot say whether it holds the quote.
    *fake.latest_rules.lock().unwrap() = Some(2);
    poll(&mut checker, &fake, &[]).await;
    assert!(transferred(&fake, &checker), "the rule set's change ends the challenge whatever the copy says");
}

#[tokio::test]
async fn a_rivals_challenge_of_a_quote_whose_own_broadcast_went_nowhere_is_not_counted_as_the_watchers() {
    let (_dir, fake, mut checker, clock) = kept_challenge("watch-quotes-kept-rival-count").await;
    // Another account challenges the quote after the count that the watcher stored.
    fake.open_of(&judged(3, true));
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(counted(&checker), 0, "the rival's challenge is not the watcher's");
    assert_eq!(checker.nonces.kept()[0].kind, Kind::Transfer, "the quote taken, the kept challenge gives way");
    clock.advance(Duration::from_millis(RESEND_MS as u64));
    poll(&mut checker, &fake, &[]).await;
    assert!(checker.nonces.kept().is_empty());
    assert_eq!(counted(&checker), 0, "nor once its nonce is passed by the transfer");
}

#[tokio::test]
async fn a_nonce_below_the_kept_ones_that_the_chain_passes_no_more_is_filled_with_a_transfer() {
    let dir = data_dir("watch-quotes-kept-gap");
    let fake = Fake::holding(&[5, 8]);
    let (mut checker, clock) = clocked(&dir);
    checker.suspects.extend([judged(3, true), judged(7, true)]);
    poll(&mut checker, &fake, &[5, 8]).await;
    // The challenge at nonce 0 lands and is released. The next, at nonce 1, goes nowhere and is stored.
    *fake.drops.lock().unwrap() = true;
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(checker.nonces.kept().iter().map(|kept| kept.sent.nonce).collect::<Vec<_>>(), [1]);
    // A reorganisation undoes the first. The agreed block shows nonce 0 unused, and nothing holds it.
    (*fake.unmined.lock().unwrap(), *fake.mined.lock().unwrap()) = (true, 0);
    *fake.drops.lock().unwrap() = false;
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(fake.sent.lock().unwrap().len(), 1, "not filled before the gap has stood a resend period");
    clock.advance(Duration::from_millis(RESEND_MS as u64));
    poll(&mut checker, &fake, &[]).await;
    let filled =
        fake.sent.lock().unwrap().iter().any(|(to, nonce, input)| (*to, *nonce, input.len()) == (challenger(), 0, 0));
    assert!(filled, "a transfer of nothing takes nonce 0");
    let mut kept: Vec<(u64, Kind)> = checker.nonces.kept().iter().map(|kept| (kept.sent.nonce, kept.kind)).collect();
    kept.sort_by_key(|(nonce, _)| *nonce);
    assert_eq!(kept, [(0, Kind::Transfer), (1, Kind::Challenge)]);
    assert_eq!(fake.challenged(), [3, 7], "and the kept challenge goes out again above it");
}

#[tokio::test]
async fn a_kept_challenge_past_its_checkpoints_window_gives_its_nonce_to_a_transfer() {
    let dir = data_dir("watch-quotes-kept-past-window");
    let fake = Fake::holding(&[5]);
    // The challenge goes out, but neither its receipt nor the agreed block shows it.
    (*fake.ignores.lock().unwrap(), *fake.receipts_fail.lock().unwrap()) = (true, true);
    *fake.unmined.lock().unwrap() = true;
    let (mut checker, clock) = clocked(&dir);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    assert_eq!(checker.nonces.kept()[0].kind, Kind::Challenge);
    assert_eq!(counted(&checker), 1, "counted once it went out");
    // The checkpoint's challenge window closes while the suspect waits for its challenge to show.
    fake.checkpoints.lock().unwrap().get_mut(&5).expect("the checkpoint").1 = NOW;
    clock.advance(Duration::from_millis(RESEND_MS as u64));
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(checker.nonces.kept()[0].kind, Kind::Transfer, "the challenge is not sent again");
    assert_eq!(last_sent(&fake), Some((challenger(), 0, 0)), "a transfer of nothing takes its nonce");
    assert_eq!(counted(&checker), 1, "and the challenge stays counted");
}

#[tokio::test]
async fn a_filled_nonce_is_filled_once_while_the_nonce_reads_fail() {
    let dir = data_dir("watch-quotes-kept-gap-reads-fail");
    let fake = Fake::holding(&[5, 8]);
    let (mut checker, clock) = clocked(&dir);
    checker.suspects.extend([judged(3, true), judged(7, true)]);
    poll(&mut checker, &fake, &[5, 8]).await;
    // The challenge at nonce 0 lands and is released. The next, at nonce 1, goes nowhere and is stored.
    *fake.drops.lock().unwrap() = true;
    poll(&mut checker, &fake, &[]).await;
    // A reorganisation undoes the first, and the gap at nonce 0 is filled once it has stood a resend period.
    (*fake.unmined.lock().unwrap(), *fake.mined.lock().unwrap()) = (true, 0);
    *fake.drops.lock().unwrap() = false;
    poll(&mut checker, &fake, &[]).await;
    clock.advance(Duration::from_millis(RESEND_MS as u64));
    poll(&mut checker, &fake, &[]).await;
    // The challenger's nonce reads then fail over several resends.
    *fake.nonce_fails.lock().unwrap() = true;
    for _ in 0..3 {
        clock.advance(Duration::from_millis(RESEND_MS as u64));
        poll(&mut checker, &fake, &[]).await;
    }
    let at_zero = checker.nonces.kept().iter().filter(|kept| kept.sent.nonce == 0).count();
    assert_eq!(at_zero, 1, "one transfer stored at nonce 0");
}

#[tokio::test]
async fn a_nonce_that_a_stored_transaction_holds_is_not_filled() {
    let (_dir, fake, mut checker, _clock) = kept_challenge("watch-quotes-kept-fill-held").await;
    checker.fill(&fake, (LATEST, challenger()), 0).await.unwrap();
    assert_eq!(checker.nonces.kept().len(), 1, "nothing more stored at the challenge's nonce");
    assert!(fake.sent.lock().unwrap().is_empty(), "and nothing sent");
}
