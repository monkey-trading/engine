//! The challenger's kept transactions: one that cannot be saved stops the poll before it goes out; one that holds the
//! others back is replaced by a transfer of nothing once its challenge no longer stands, and signed again at higher
//! fees once the chain's gas price passes its fee cap, while the balance pays; a send every provider refuses is paged,
//! and a hold that lasts too; a challenge whose broadcast went unanswered is counted once a search finds it; and what
//! another deployment kept is let go.

use std::time::Duration;

use super::*;
use crate::test_support::capture_alerts_and_resolutions;
use crate::watch::prove::account::Account as Signer;
use crate::watch::quotes::nonces::{Kind, RESEND_MS, Unsaved};

/// The challenger's address.
fn challenger() -> Address {
    Signer::from_key(SigningKey::from_slice(&KEY).unwrap(), 31_337).address
}

/// The check in `dir` with a challenger, on a clock the test moves on.
fn clocked(dir: &Path) -> (Checker, Arc<TestClock>) {
    let clock = Arc::new(TestClock::at(TS + 40_000));
    let sources = Sources::open(&SourcesSection::default()).unwrap();
    (checker_clocked(dir, true, sources, clock.clone()), clock)
}

/// The challenges counted for BTC.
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
    // The file the kept transactions are written through cannot be made.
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
    // Rule set 2 is current at the latest block when the kept challenge is due to go again.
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
    // A balance that pays for no more sends it again as it is.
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
    assert_eq!(
        (kept.kind, kept.sent.superseded, kept.challenges),
        (Kind::Challenge, vec![first.hash], vec![first.hash, kept.sent.hash])
    );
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
    // A restart raises both again from what it kept, and resolves neither.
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
    // Once the providers take it and the chain passes its nonce, both resolve.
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
    // A provider takes it without answering, and the agreed block is behind its landing.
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
async fn transactions_kept_for_another_deployment_are_let_go() {
    let dir = data_dir("watch-quotes-kept-deployment");
    let fake = Fake::holding(&[5]);
    *fake.drops.lock().unwrap() = true;
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    assert_eq!(Nonces::open(&dir, (31_337, VAULT)).unwrap().kept().len(), 1);
    assert!(Nonces::open(&dir, (1, VAULT)).unwrap().kept().is_empty(), "another chain's");
    assert!(Nonces::open(&dir, (31_337, Address::repeat_byte(0x12))).unwrap().kept().is_empty(), "another vault's");
}
