//! When the voter stops following a challenge: only once its own commitment is settled and, in a challenge that pays
//! it, every loser settled and nothing left to claim, however long after the reveal window it first polls; and only once
//! the final block holds that end and every settlement its pool needs, so a reorganisation that undoes the end finds
//! the challenge still followed, and one that undoes a resolution or drops a settlement under it is swept again from the
//! first committed voter; and in a challenge that pays it, only after a complete scan of the commitments.

use std::sync::{Arc, Mutex};

use alloy::primitives::{Address, U256};

use crate::vote::chain::{Answer, CLOSED, RESOLVED, Vote};
use crate::vote::tests::fake::{Fake, OPENED, PERIOD, challenge, ours};
use crate::vote::tests::voter::{coinbase, drained, open};
use crate::vote::tests::{BTC, TS, data_dir, prices, tracked};

#[tokio::test]
async fn a_voter_first_polling_long_after_the_reveal_window_settles_the_losers_and_claims_before_it_stops() {
    let dir = data_dir("vote-retire-late", vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    let url = coinbase(Arc::new(Mutex::new(false))).await;
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]);
    // A month past the reveal window: rejected, the voter inside, its own commitment settled before it stopped, and an
    // outside loser nobody has settled.
    *fake.time.lock().unwrap() = OPENED + 2 * PERIOD + 31 * 86_400;
    {
        let mut challenges = fake.challenges.lock().unwrap();
        let opening = &mut challenges[0].opening;
        (opening.status, opening.outcome, opening.quorum) = (RESOLVED, 2, true);
        challenges[0].tally.payoutWeight = U256::from(100);
    }
    let loser = Address::repeat_byte(0xa1);
    let vote =
        |counted: u64, answer: Answer| Vote { counted: U256::from(counted), answer: answer as u8, ..Vote::default() };
    let settled = Vote { settled: true, ..vote(100, Answer::Inside) };
    fake.votes.lock().unwrap().extend([((1, ours()), settled), ((1, loser), vote(200, Answer::Outside))]);
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    assert_eq!(voter.chain().settled(), [loser], "the loser's commitment, into the pool");
    voter.step().await;
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("settle", 1), ("claim", 1)], "the claim once the pool is whole");
    // 10% of the loser's 200, all the voter's.
    assert_eq!(voter.chain().votes.lock().unwrap()[&(1, ours())].claimedMonkey, U256::from(20));
    drop(voter.into_chain());
    assert!(tracked(&dir).is_empty(), "nothing left to do there");
}

#[tokio::test]
async fn an_end_the_final_block_does_not_hold_is_followed_and_a_reorganisation_that_undoes_it_is_acted_on() {
    let dir = data_dir("vote-retire-final", vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    let url = coinbase(Arc::new(Mutex::new(false))).await;
    let mut voter = open(&dir, &url, Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]));
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("commit", 1)]);
    // In the reveal window, the latest block shows the challenge closed and the commitment settled before the voter
    // revealed; the final block still holds it open and the commitment unsettled.
    let fake = voter.into_chain();
    *fake.time.lock().unwrap() = OPENED + PERIOD + 60;
    let finals = (fake.challenges.lock().unwrap().clone(), fake.votes.lock().unwrap().clone());
    *fake.finals.lock().unwrap() = Some(finals.clone());
    fake.challenges.lock().unwrap()[0].opening.status = CLOSED;
    fake.votes.lock().unwrap().get_mut(&(1, ours())).unwrap().settled = true;
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    voter.step().await;
    let fake = voter.into_chain();
    assert_eq!(fake.calls(), [("commit", 1)], "nothing to send for a closed challenge settled");
    assert_eq!(tracked(&dir), [1], "followed until the final block holds its end");
    // A reorganisation undoes the end: the challenge is open again in its reveal window, and the voter reveals.
    *fake.challenges.lock().unwrap() = finals.0;
    *fake.votes.lock().unwrap() = finals.1;
    *fake.finals.lock().unwrap() = None;
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("commit", 1), ("reveal", 1)]);
}

#[tokio::test]
async fn a_resolution_a_reorganisation_undoes_is_swept_again_once_redone() {
    let dir = data_dir("vote-retire-redone", vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    let url = coinbase(Arc::new(Mutex::new(false))).await;
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]);
    // Past the reveal window, the voter inside and an outside loser, both revealed.
    *fake.time.lock().unwrap() = OPENED + 2 * PERIOD + 60;
    fake.challenges.lock().unwrap()[0].tally.payoutWeight = U256::from(100);
    let loser = Address::repeat_byte(0xa1);
    let vote =
        |counted: u64, answer: Answer| Vote { counted: U256::from(counted), answer: answer as u8, ..Vote::default() };
    fake.votes
        .lock()
        .unwrap()
        .extend([((1, ours()), vote(100, Answer::Inside)), ((1, loser), vote(200, Answer::Outside))]);
    let before = (fake.challenges.lock().unwrap().clone(), fake.votes.lock().unwrap().clone());
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("resolve", 1), ("settle", 1), ("settle", 1)], "resolved, then both settled");
    // A reorganisation undoes the resolution and both settlements.
    *voter.chain().challenges.lock().unwrap() = before.0;
    *voter.chain().votes.lock().unwrap() = before.1;
    for _ in 0..4 {
        voter.step().await;
    }
    let calls = voter.chain().calls();
    assert_eq!(calls[3..], [("resolve", 1), ("settle", 1), ("settle", 1), ("claim", 1)], "the loser settled again");
    assert_eq!(voter.chain().settled()[2..], [ours(), loser]);
    assert_eq!(voter.chain().votes.lock().unwrap()[&(1, ours())].claimedMonkey, U256::from(20));
}

#[tokio::test]
async fn a_settlement_a_reorganisation_drops_under_a_standing_resolution_is_swept_again() {
    let dir = data_dir("vote-retire-dropped", vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    let url = coinbase(Arc::new(Mutex::new(false))).await;
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]);
    // Rejected, the voter inside with its own commitment settled, and an outside loser nobody has settled.
    *fake.time.lock().unwrap() = OPENED + 2 * PERIOD + 60;
    {
        let mut challenges = fake.challenges.lock().unwrap();
        let opening = &mut challenges[0].opening;
        (opening.status, opening.outcome, opening.quorum) = (RESOLVED, 2, true);
        challenges[0].tally.payoutWeight = U256::from(100);
    }
    let loser = Address::repeat_byte(0xa1);
    let vote =
        |counted: u64, answer: Answer| Vote { counted: U256::from(counted), answer: answer as u8, ..Vote::default() };
    let settled = Vote { settled: true, ..vote(100, Answer::Inside) };
    fake.votes.lock().unwrap().extend([((1, ours()), settled), ((1, loser), vote(200, Answer::Outside))]);
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("settle", 1), ("claim", 1)]);
    // A reorganisation drops the loser's settlement and the claim after it; the resolution stands.
    {
        let fake = voter.chain();
        fake.challenges.lock().unwrap()[0].tally.pool = U256::ZERO;
        let mut votes = fake.votes.lock().unwrap();
        votes.get_mut(&(1, loser)).unwrap().settled = false;
        votes.get_mut(&(1, ours())).unwrap().claimedMonkey = U256::ZERO;
    }
    for _ in 0..4 {
        voter.step().await;
    }
    let calls = [("settle", 1), ("claim", 1), ("settle", 1), ("claim", 1)];
    assert_eq!(voter.chain().calls(), calls, "the loser settled again, and the pool claimed again");
    assert_eq!(voter.chain().votes.lock().unwrap()[&(1, ours())].claimedMonkey, U256::from(20));
    drop(voter.into_chain());
    assert!(tracked(&dir).is_empty(), "followed until the final block holds every settlement");
}

#[tokio::test]
async fn a_paying_challenge_is_claimed_and_retired_only_after_a_complete_scan_of_its_commitments() {
    let (_guard, mut alerts, _) = crate::test_support::capture_alerts_and_resolutions();
    let dir = data_dir("vote-retire-incomplete", vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    let url = coinbase(Arc::new(Mutex::new(false))).await;
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]);
    // Rejected, the voter inside with its own commitment settled, and an outside loser nobody has settled; most
    // providers do not read the commitments whole, though the one that does finds the loser.
    *fake.time.lock().unwrap() = OPENED + 2 * PERIOD + 60;
    {
        let mut challenges = fake.challenges.lock().unwrap();
        let opening = &mut challenges[0].opening;
        (opening.status, opening.outcome, opening.quorum) = (RESOLVED, 2, true);
        challenges[0].tally.payoutWeight = U256::from(100);
    }
    let loser = Address::repeat_byte(0xa1);
    let vote =
        |counted: u64, answer: Answer| Vote { counted: U256::from(counted), answer: answer as u8, ..Vote::default() };
    let settled = Vote { settled: true, ..vote(100, Answer::Inside) };
    fake.votes.lock().unwrap().extend([((1, ours()), settled), ((1, loser), vote(200, Answer::Outside))]);
    *fake.scan_incomplete.lock().unwrap() = true;
    let mut voter = open(&dir, &url, fake);
    for _ in 0..3 {
        voter.step().await;
    }
    assert_eq!(voter.chain().calls(), [("settle", 1)], "the loser found is settled, but nothing is claimed");
    assert!(drained(&mut alerts, "alert").contains(&"vote_failed WARN 1 settle".to_owned()));
    let fake = voter.into_chain();
    assert_eq!(tracked(&dir), [1], "followed until a scan is complete");
    // A complete scan finds no other commitment to settle: the voter claims, then stops following the challenge.
    *fake.scan_incomplete.lock().unwrap() = false;
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("settle", 1), ("claim", 1)]);
    drop(voter.into_chain());
    assert!(tracked(&dir).is_empty());
}
