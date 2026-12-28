//! What a refusal means against the fake vote contract: an estimate the providers do not agree on refuses nothing, a
//! commitment the chain refuses is given up only once a fresh read shows its window closed or the voter without
//! weight, and a settlement the chain refuses is done only once a fresh read shows it settled, or no longer due.

use std::sync::{Arc, Mutex};

use alloy::primitives::{Address, U256};

use crate::test_support::capture_alerts_and_resolutions;
use crate::vote::chain::{Answer, RESOLVED, Vote};
use crate::vote::store::Store;
use crate::vote::tests::fake::{Fake, OPENED, PERIOD, challenge, ours};
use crate::vote::tests::voter::{coinbase, drained, open};
use crate::vote::tests::{BTC, TS, data_dir, prices};

/// A fresh data directory named `name`, its copy holding BTC's quote of 100, and Coinbase's stand-in.
async fn setup(name: &str) -> (std::path::PathBuf, String) {
    let dir = data_dir(name, vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    (dir, coinbase(Arc::new(Mutex::new(false))).await)
}

#[tokio::test]
async fn a_commitment_whose_estimate_finds_no_majority_is_tried_again_and_never_given_up() {
    let (dir, url) = setup("vote-refusal-estimate").await;
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]);
    *fake.estimate_fails.lock().unwrap() = true;
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    assert!(voter.chain().calls().is_empty());
    *voter.chain().estimate_fails.lock().unwrap() = false;
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("commit", 1)], "tried again once the providers agree");
    drop(voter.into_chain());
    assert!(!Store::open(&dir.join("vote")).unwrap().record(1).unwrap().refused, "never kept as refused");
}

#[tokio::test]
async fn a_refused_commitment_is_tried_again_while_its_window_is_open_and_the_voter_has_weight() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let (dir, url) = setup("vote-refusal-commit").await;
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]);
    // Weight at the snapshot, and the window open: a refusal then has a passing cause, as other votes' reservations.
    *fake.weight.lock().unwrap() = U256::from(100);
    *fake.refuses.lock().unwrap() = true;
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    assert_eq!(drained(&mut alerts, "alert"), ["vote_failed WARN 1 commit"]);
    *voter.chain().refuses.lock().unwrap() = false;
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("commit", 1)], "tried again at the next poll");
    // With no weight at the snapshot, the same refusal is final.
    let (dir, url) = setup("vote-refusal-commit-weightless").await;
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]);
    *fake.refuses.lock().unwrap() = true;
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    *voter.chain().refuses.lock().unwrap() = false;
    voter.step().await;
    assert!(voter.chain().calls().is_empty(), "given up for good");
    drop(voter.into_chain());
    assert!(Store::open(&dir.join("vote")).unwrap().record(1).unwrap().refused);
}

#[tokio::test]
async fn a_settlement_the_chain_refuses_while_it_shows_it_due_warns_and_is_tried_again() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let (dir, url) = setup("vote-refusal-settle").await;
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]);
    *fake.time.lock().unwrap() = OPENED + 2 * PERIOD + 60;
    {
        // Rejected with a quorum: the voter, inside, is paid; the loser's slash pays its pool.
        let mut challenges = fake.challenges.lock().unwrap();
        let resolved = &mut challenges[0];
        (resolved.opening.status, resolved.opening.outcome, resolved.opening.quorum) = (RESOLVED, 2, true);
        (resolved.tally.payoutWeight, resolved.tally.forfeited) = (U256::from(100), U256::from(10));
    }
    let loser = Address::repeat_byte(0xa1);
    let vote = |answer: Answer| Vote { counted: U256::from(100), answer: answer as u8, ..Vote::default() };
    fake.votes.lock().unwrap().extend([((1, ours()), vote(Answer::Inside)), ((1, loser), vote(Answer::Outside))]);
    // The chain refuses both settlements, though it shows both due.
    fake.refuses_settling.lock().unwrap().extend([ours(), loser]);
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    assert!(voter.chain().calls().is_empty(), "nothing settled, nothing claimed");
    let warned = drained(&mut alerts, "alert");
    assert!(!warned.is_empty() && warned.iter().all(|alert| alert == "vote_failed WARN 1 settle"), "{warned:?}");
    voter.chain().refuses_settling.lock().unwrap().clear();
    voter.step().await;
    voter.step().await;
    assert_eq!(voter.chain().settled(), [ours(), loser], "neither taken as settled, nor skipped");
    assert_eq!(voter.chain().calls(), [("settle", 1), ("settle", 1), ("claim", 1), ("payout", 0)]);
}

#[tokio::test]
async fn a_refused_own_settlement_is_not_taken_as_done_where_the_vote_pays_nothing() {
    let (dir, url) = setup("vote-refusal-own").await;
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]);
    *fake.time.lock().unwrap() = OPENED + 2 * PERIOD + 60;
    {
        // Upheld against the voter's inside answer: nothing pays it, so it settles its own commitment and stops.
        let mut challenges = fake.challenges.lock().unwrap();
        let resolved = &mut challenges[0];
        (resolved.opening.status, resolved.opening.outcome, resolved.opening.quorum) = (RESOLVED, 1, true);
    }
    let inside = Vote { counted: U256::from(100), answer: Answer::Inside as u8, ..Vote::default() };
    fake.votes.lock().unwrap().insert((1, ours()), inside);
    fake.refuses_settling.lock().unwrap().insert(ours());
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    assert!(voter.chain().calls().is_empty());
    voter.chain().refuses_settling.lock().unwrap().clear();
    voter.step().await;
    assert_eq!(voter.chain().settled(), [ours()], "still followed, and settled once the chain takes it");
}
