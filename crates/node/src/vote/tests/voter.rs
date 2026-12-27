//! The loop against the fake vote contract: one commitment a challenge, kept before it is sent and revealed from the
//! kept salt after a restart; none past the commit window, none again once refused, and an inconclusive one when the
//! copy still lacks the command in the window's last tenth; a decision kept for another challenge at the id set aside
//! and never revealed as this one's; claims while the share grows, its USDC paid out of the bond
//! escrow to its account, again after a refusal; a reveal while the copy's scan is unfinished; and the alerts.

use std::path::Path;
use std::sync::{Arc, Mutex};

use alloy::primitives::{Address, U256};
use axum::Json;
use axum::routing::get;
use serde_json::json;

use crate::test_support::{Alert, capture_alerts_and_resolutions};
use crate::vote::chain::{Answer, RESOLVED, Vote, commitment_of};
use crate::vote::store::{Store, show};
use crate::vote::tests::fake::{CONTRACT, Fake, OPENED, PERIOD, challenge, deployment, ours};
use crate::vote::tests::{BTC, TS, data_dir, prices, section, serve, tracked};
use crate::vote::voter::Voter;
use crate::watch::availability::Account;

/// Coinbase's stand-in, its trades around 100 so a quote of 100 is inside, failing while `failing` is set.
pub(super) async fn coinbase(failing: Arc<Mutex<bool>>) -> String {
    let time = chrono::DateTime::from_timestamp_millis(TS).unwrap().to_rfc3339();
    let trades = json!({"trades": [{"trade_id": "1", "price": "99.99", "size": "1", "time": time}]});
    let app = axum::Router::new().route(
        "/api/v3/brokerage/market/products/{product}/ticker",
        get(move || {
            let (trades, failing) = (trades.clone(), *failing.lock().unwrap());
            async move { if failing { Err(axum::http::StatusCode::BAD_GATEWAY) } else { Ok(Json(trades)) } }
        }),
    );
    serve(app).await
}

/// The voter over `dir`, reading Coinbase at `url`, through `fake`.
pub(super) fn open(dir: &Path, url: &str, fake: Fake) -> Voter<Fake> {
    let section = section(dir, CONTRACT, url);
    let account = Account::load(&section.key_file, 31_337).unwrap();
    Voter::open(&section, dir, account, fake).unwrap()
}

/// Resolves `fake`'s first challenge rejected, its inside voters, counted 100 in all, sharing `pool` MONKEY and 10 USDC.
fn rejected(fake: &Fake, pool: u64) {
    let mut challenges = fake.challenges.lock().unwrap();
    let resolved = &mut challenges[0];
    (resolved.opening.status, resolved.opening.outcome, resolved.opening.quorum) = (RESOLVED, 2, true);
    (resolved.tally.payoutWeight, resolved.tally.pool, resolved.tally.forfeited) =
        (U256::from(100), U256::from(pool), U256::from(10));
}

/// The alerts and resolutions received so far, each as its name and fields.
pub(super) fn drained(alerts: &mut tokio::sync::mpsc::UnboundedReceiver<Alert>, key: &str) -> Vec<String> {
    std::iter::from_fn(|| alerts.try_recv().ok())
        .map(|alert| {
            let fields: Vec<_> = ["challenge", "step"].iter().filter_map(|name| alert.get(*name)).cloned().collect();
            format!("{} {} {}", alert[key], alert["level"], fields.join(" "))
        })
        .collect()
}

#[tokio::test]
async fn one_commitment_is_kept_before_it_is_sent_and_revealed_from_the_kept_salt_after_a_restart() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let dir = data_dir("vote-loop-commit", vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    let url = coinbase(Arc::new(Mutex::new(false))).await;
    let mut voter = open(&dir, &url, Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]));
    voter.step().await;
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("commit", 1)], "committed once");
    let fake = voter.into_chain();
    let record = Store::open(&dir.join("vote")).unwrap().record(1).cloned().expect("kept");
    assert_eq!(record.decision.answer, Answer::Inside, "{}", record.decision.reason);
    let held = fake.votes.lock().unwrap()[&(1, ours())].commitment;
    assert_eq!(held, commitment_of(1, ours(), Answer::Inside, record.salt), "the kept salt hides the kept answer");
    // A restart in the reveal window reveals what it committed, which the contract checks against the commitment.
    *fake.time.lock().unwrap() = OPENED + PERIOD + 60;
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("commit", 1), ("reveal", 1)]);
    assert_eq!(voter.chain().votes.lock().unwrap()[&(1, ours())].answer, Answer::Inside as u8);
    let shown = show(&dir.join("vote"), 1).unwrap();
    assert!(shown.contains("\"answer\": \"inside\"") && !shown.contains("salt"), "{shown}");
    assert!(drained(&mut alerts, "alert").is_empty(), "nothing failed");
}

#[tokio::test]
async fn no_commitment_past_the_window_and_none_again_once_the_chain_refuses_it() {
    let dir = data_dir("vote-loop-refused", vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    let url = coinbase(Arc::new(Mutex::new(false))).await;
    let mut closed = challenge(3, BTC, "coinbase", "100", TS);
    closed.opening.commitEnds = OPENED;
    let fake = Fake::holding(vec![closed, challenge(3, BTC, "coinbase", "100", TS)]);
    *fake.refuses.lock().unwrap() = true;
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    voter.step().await;
    let fake = voter.into_chain();
    assert!(fake.sent.lock().unwrap().is_empty());
    assert_eq!(*fake.estimates.lock().unwrap(), 1, "the refused commitment is estimated once and not sent again");
    let store = Store::open(&dir.join("vote")).unwrap();
    assert!(store.record(1).is_none(), "nothing decided past the commit window");
    assert!(store.record(2).expect("kept").refused);
    assert_eq!(store.state(deployment()).unwrap().tracked, [1, 2].into(), "both followed to their resolution");
}

#[tokio::test]
async fn a_command_the_copy_lacks_waits_until_the_commit_windows_last_tenth_then_is_inconclusive() {
    let dir = data_dir("vote-loop-lacking", Vec::new());
    let url = coinbase(Arc::new(Mutex::new(false))).await;
    let mut voter = open(&dir, &url, Fake::holding(vec![challenge(9, BTC, "coinbase", "100", TS)]));
    voter.step().await;
    assert!(voter.chain().calls().is_empty(), "the decision waits for the copy");
    *voter.chain().time.lock().unwrap() = OPENED + PERIOD - PERIOD / 10;
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("commit", 1)]);
    drop(voter);
    let record = Store::open(&dir.join("vote")).unwrap().record(1).cloned().unwrap();
    assert_eq!(record.decision.answer, Answer::Inconclusive, "{}", record.decision.reason);
}

#[tokio::test]
async fn failures_warn_until_they_succeed_an_unrevealed_commitment_pages_and_claims_follow_the_pool() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let dir = data_dir("vote-loop-alerts", vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    let failing = Arc::new(Mutex::new(true));
    let url = coinbase(failing.clone()).await;
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]);
    *fake.balance.lock().unwrap() = U256::from(1);
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    assert_eq!(drained(&mut alerts, "alert"), ["vote_failed WARN 1 decide", "vote_balance_low WARN "]);
    *failing.lock().unwrap() = false;
    *voter.chain().balance.lock().unwrap() = U256::from(1_000);
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("commit", 1)]);
    let ended = drained(&mut resolved, "alert_resolved");
    assert!(ended.contains(&"vote_failed INFO 1 decide".to_owned()), "{ended:?}");
    assert!(ended.contains(&"vote_balance_low INFO ".to_owned()), "{ended:?}");
    // In the reveal window's last quarter, a reveal the chain refuses warns and pages until it lands.
    *voter.chain().time.lock().unwrap() = OPENED + 2 * PERIOD - PERIOD / 4;
    *voter.chain().refuses.lock().unwrap() = true;
    voter.step().await;
    assert_eq!(drained(&mut alerts, "alert"), ["vote_failed WARN 1 reveal", "vote_unrevealed ERROR 1"]);
    *voter.chain().refuses.lock().unwrap() = false;
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("commit", 1), ("reveal", 1)]);
    assert!(drained(&mut alerts, "alert").is_empty(), "the landed reveal pages no more");
    let ended = drained(&mut resolved, "alert_resolved");
    assert!(
        ended.contains(&"vote_failed INFO 1 reveal".to_owned()) && ended.contains(&"vote_unrevealed INFO 1".to_owned())
    );
    // Rejected, the inside voters share the pool and the forfeit; a claim takes the share, again as the pool grows, and
    // the USDC the first credits in the escrow is paid out to the voter's account.
    *voter.chain().time.lock().unwrap() = OPENED + 2 * PERIOD + 60;
    rejected(voter.chain(), 50);
    voter.step().await;
    rejected(voter.chain(), 80);
    voter.step().await;
    voter.step().await;
    let calls = [("commit", 1), ("reveal", 1), ("settle", 1), ("claim", 1), ("payout", 0), ("claim", 1)];
    assert_eq!(voter.chain().calls(), calls, "its own commitment settled first");
    let vote = voter.chain().votes.lock().unwrap()[&(1, ours())].clone();
    assert_eq!((vote.claimedMonkey, vote.claimedUsdc), (U256::from(80), U256::from(10)));
    assert_eq!(*voter.chain().paid.lock().unwrap(), U256::from(10), "the USDC reached the voter's account");
    let fake = voter.into_chain();
    assert!(tracked(&dir).is_empty(), "nothing left to claim");
    drop(fake);
}

#[tokio::test]
async fn a_usdc_share_is_paid_out_of_the_escrow_to_the_voters_account_and_a_refused_payout_is_tried_again() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let dir = data_dir("vote-loop-payout", vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    let url = coinbase(Arc::new(Mutex::new(false))).await;
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]);
    // The voter answered inside a challenge that was rejected, and its share of the forfeited bond is 10.
    let vote = Vote { counted: U256::from(100), answer: Answer::Inside as u8, ..Vote::default() };
    fake.votes.lock().unwrap().insert((1, ours()), vote);
    *fake.time.lock().unwrap() = OPENED + 2 * PERIOD + 60;
    rejected(&fake, 0);
    *fake.escrow_refuses.lock().unwrap() = true;
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("settle", 1), ("claim", 1)]);
    assert_eq!(*voter.chain().credit.lock().unwrap(), U256::from(10), "the claim credits the escrow");
    assert_eq!(drained(&mut alerts, "alert"), ["vote_failed WARN payout"], "the refused payout warns");
    *voter.chain().escrow_refuses.lock().unwrap() = false;
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("settle", 1), ("claim", 1), ("payout", 0)]);
    let (credit, paid) = (*voter.chain().credit.lock().unwrap(), *voter.chain().paid.lock().unwrap());
    assert_eq!((credit, paid), (U256::ZERO, U256::from(10)), "the credit paid out to the voter's account");
    let ended = drained(&mut resolved, "alert_resolved");
    assert!(ended.contains(&"vote_failed INFO payout".to_owned()), "{ended:?}");
    voter.step().await;
    assert_eq!(voter.chain().calls().len(), 3, "nothing left to pay out");
    assert!(drained(&mut alerts, "alert").is_empty());
}

#[tokio::test]
async fn a_decision_kept_for_another_challenge_at_the_id_is_set_aside_and_the_challenge_decided_afresh() {
    let quotes = [("coinbase", "100", TS, None), ("coinbase", "99", TS + 1, None)];
    let dir = data_dir("vote-loop-replaced", vec![prices(3, BTC, &quotes)]);
    let url = coinbase(Arc::new(Mutex::new(false))).await;
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]);
    // The decision is kept, but the commitment is not sent: the estimate finds no majority.
    *fake.estimate_fails.lock().unwrap() = true;
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    assert!(voter.chain().calls().is_empty());
    // A reorganisation puts another challenge at the id: another challenger, of another quote, at 99.
    {
        let mut challenges = voter.chain().challenges.lock().unwrap();
        let replaced = &mut challenges[0];
        (replaced.quote.mid, replaced.quote.ts) = ("99".to_owned(), TS as u64 + 1);
        replaced.opening.challenger = Address::repeat_byte(0xcb);
    }
    *voter.chain().estimate_fails.lock().unwrap() = false;
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("commit", 1)]);
    let fake = voter.into_chain();
    let store = Store::open(&dir.join("vote")).unwrap();
    let record = store.record(1).cloned().expect("decided afresh");
    assert_eq!((record.decision.quote.mid.as_str(), record.decision.answer), ("99", Answer::Outside), "the new quote");
    assert!(dir.join("vote/challenges/1.aside-1.json").exists(), "the old decision kept, set aside");
    let held = fake.votes.lock().unwrap()[&(1, ours())].commitment;
    assert_eq!(held, commitment_of(1, ours(), Answer::Outside, record.salt), "committed under the new salt");
}

#[tokio::test]
async fn an_answer_decided_for_another_challenge_at_the_id_is_never_revealed_as_this_ones() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let dir = data_dir("vote-loop-replaced-reveal", vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    let url = coinbase(Arc::new(Mutex::new(false))).await;
    let mut voter = open(&dir, &url, Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]));
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("commit", 1)]);
    // Another challenge takes the id while the commitment stands on chain, as a reorganisation that re-includes it.
    voter.chain().challenges.lock().unwrap()[0].opening.challenger = Address::repeat_byte(0xcb);
    *voter.chain().time.lock().unwrap() = OPENED + PERIOD;
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("commit", 1)], "nothing revealed");
    assert_eq!(drained(&mut alerts, "alert"), ["vote_failed WARN 1 reveal"]);
}

#[tokio::test]
async fn a_reveal_goes_out_while_the_copys_scan_is_unfinished_and_a_decision_waits_for_the_scan() {
    let dir = data_dir("vote-loop-scan", vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    let url = coinbase(Arc::new(Mutex::new(false))).await;
    // The second challenge names a quote the copy does not hold yet, in a commit window that ends with the first's
    // reveal window.
    let mut second = challenge(4, BTC, "coinbase", "100", TS);
    (second.opening.commitEnds, second.opening.revealEnds) = (OPENED + 2 * PERIOD, OPENED + 3 * PERIOD);
    let mut voter = open(&dir, &url, Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS), second]));
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("commit", 1)], "the second waits for the copy");
    // The copy gains the quote. The voter restarts with no catalog, scanning one line of the copy a poll, as a scan
    // of a long copy spreads over polls, and the first challenge's reveal window opens.
    let fake = voter.into_chain();
    crate::vote::tests::write_segment(&dir.join("copy"), 4, &[prices(4, BTC, &[("coinbase", "100", TS, None)])]);
    std::fs::remove_file(dir.join("vote/catalog.json")).unwrap();
    *fake.time.lock().unwrap() = OPENED + PERIOD + 60;
    let mut voter = open(&dir, &url, fake).with_scan_budget(1);
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("commit", 1), ("reveal", 1)], "revealed with the scan at its first line");
    assert_eq!(voter.catalog_through(), Some(1));
    voter.step().await;
    voter.step().await;
    assert_eq!(voter.chain().calls().len(), 2, "the second's decision waits for the scan to reach its command");
    voter.step().await;
    assert_eq!(voter.catalog_through(), Some(4));
    assert_eq!(voter.chain().calls(), [("commit", 1), ("reveal", 1), ("commit", 2)]);
}
