//! How the loop ends challenges against the fake vote contract: a challenge resolved once its reveal window ends and
//! not before, one closed as soon as its checkpoint is struck or posted again under another signer epoch, a refusal
//! warning only once it has lasted, the voter's own commitment settled whatever the outcome, the commitments whose slash
//! pays its pool settled before its claim, the others left alone, and in a vote without a quorum no pool sought and no
//! claim.

use std::sync::{Arc, Mutex};

use alloy::primitives::{Address, U256};

use crate::test_support::capture_alerts_and_resolutions;
use crate::vote::chain::{Answer, CLOSED, RESOLVED, Vote};
use crate::vote::tests::fake::{Fake, OPENED, PERIOD, challenge, ours};
use crate::vote::tests::voter::{coinbase, drained, open};
use crate::vote::tests::{BTC, TS, data_dir, prices, tracked};

/// A fresh data directory named `name`, its copy holding BTC's quote of 100, and Coinbase's stand-in.
async fn setup(name: &str) -> (std::path::PathBuf, String) {
    let dir = data_dir(name, vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    (dir, coinbase(Arc::new(Mutex::new(false))).await)
}

#[tokio::test]
async fn a_challenge_is_resolved_once_its_reveal_window_ends_and_closed_once_its_checkpoint_is_struck() {
    let (dir, url) = setup("vote-ending-resolve").await;
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS), challenge(3, BTC, "coinbase", "100", TS)]);
    // Past the commit window, so the voter commits to neither: it ends them all the same.
    *fake.time.lock().unwrap() = OPENED + PERIOD;
    fake.struck.lock().unwrap().insert(2);
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("close", 2)], "closed inside the reveal window once its checkpoint is struck");
    *voter.chain().time.lock().unwrap() = OPENED + 2 * PERIOD - 1;
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("close", 2)], "not resolved before the reveal window ends");
    *voter.chain().time.lock().unwrap() = OPENED + 2 * PERIOD;
    voter.step().await;
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("close", 2), ("resolve", 1)], "each ended once");
    drop(voter.into_chain());
    assert!(tracked(&dir).is_empty(), "neither followed further");
}

#[tokio::test]
async fn a_refused_resolution_warns_only_once_it_has_lasted() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let (dir, url) = setup("vote-ending-refused").await;
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]);
    *fake.time.lock().unwrap() = OPENED + 2 * PERIOD;
    *fake.refuses.lock().unwrap() = true;
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    voter.step().await;
    assert!(drained(&mut alerts, "alert").is_empty(), "another caller may have resolved it first");
    voter.step().await;
    assert_eq!(drained(&mut alerts, "alert"), ["vote_failed WARN 1 resolve"]);
    *voter.chain().refuses.lock().unwrap() = false;
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("resolve", 1)]);
    assert!(drained(&mut resolved, "alert_resolved").contains(&"vote_failed INFO 1 resolve".to_owned()));
}

#[tokio::test]
async fn the_commitments_whose_slash_pays_the_pool_are_settled_before_the_claim() {
    let (dir, url) = setup("vote-ending-settle").await;
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]);
    *fake.time.lock().unwrap() = OPENED + 2 * PERIOD + 60;
    {
        // Rejected: the voter and a fellow inside voter, counted 150 together, share the pool.
        let mut challenges = fake.challenges.lock().unwrap();
        let resolved = &mut challenges[0];
        (resolved.opening.status, resolved.opening.outcome, resolved.opening.quorum, resolved.tally.payoutWeight) =
            (RESOLVED, 2, true, U256::from(150));
    }
    let (loser, silent, winner, settled) = (
        Address::repeat_byte(0xa1),
        Address::repeat_byte(0xb1),
        Address::repeat_byte(0xc1),
        Address::repeat_byte(0xd1),
    );
    let vote =
        |counted: u64, answer: Answer| Vote { counted: U256::from(counted), answer: answer as u8, ..Vote::default() };
    fake.votes.lock().unwrap().extend([
        ((1, ours()), vote(100, Answer::Inside)),
        ((1, loser), vote(200, Answer::Outside)),
        ((1, silent), Vote { counted: U256::from(100), ..Vote::default() }),
        ((1, winner), vote(50, Answer::Inside)),
        ((1, settled), Vote { settled: true, ..vote(300, Answer::Outside) }),
    ]);
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    let expected = [ours(), loser, silent];
    assert_eq!(voter.chain().settled(), expected, "its own, then the loser and the unrevealed one, not the others");
    assert_eq!(voter.chain().calls(), [("settle", 1); 3], "no claim while the pool is still filling");
    // 10% of the loser's 200 and 1% of the silent 100: 21, of which the voter's share is 100 of 150.
    assert_eq!(voter.chain().challenges.lock().unwrap()[0].tally.pool, U256::from(21));
    voter.step().await;
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("settle", 1), ("settle", 1), ("settle", 1), ("claim", 1)]);
    assert_eq!(voter.chain().votes.lock().unwrap()[&(1, ours())].claimedMonkey, U256::from(14));
}

#[tokio::test]
async fn the_voters_own_commitment_is_settled_once_its_challenge_closes_or_is_lost() {
    let (dir, url) = setup("vote-ending-own").await;
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS), challenge(3, BTC, "coinbase", "100", TS)]);
    *fake.time.lock().unwrap() = OPENED + 2 * PERIOD + 60;
    {
        // The first closed by another dispute's strike; the second upheld, against the voter's inside answer.
        let mut challenges = fake.challenges.lock().unwrap();
        challenges[0].opening.status = CLOSED;
        (challenges[1].opening.status, challenges[1].opening.outcome) = (RESOLVED, 1);
        challenges[1].tally.payoutWeight = U256::from(300);
    }
    let inside = Vote { counted: U256::from(100), answer: Answer::Inside as u8, ..Vote::default() };
    fake.votes.lock().unwrap().extend([((1, ours()), inside.clone()), ((2, ours()), inside)]);
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("settle", 1), ("settle", 2)], "each settled once, and nothing claimed");
    assert_eq!(voter.chain().settled(), [ours(), ours()]);
    // The lost vote's slash of 10% of its 100 is the winners'; the closed one slashes nothing.
    let pools: Vec<U256> = voter.chain().challenges.lock().unwrap().iter().map(|c| c.tally.pool).collect();
    assert_eq!(pools, [U256::ZERO, U256::from(10)]);
    drop(voter.into_chain());
    assert!(tracked(&dir).is_empty(), "neither followed further");
}

#[tokio::test]
async fn a_checkpoint_posted_again_under_another_signer_epoch_is_another_and_its_challenge_closes() {
    let (dir, url) = setup("vote-ending-reposted").await;
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]);
    *fake.time.lock().unwrap() = OPENED + PERIOD;
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    assert!(voter.chain().calls().is_empty(), "the checkpoint stands as challenged");
    // Posted again at its seq, in the same second over the same points, under the next signer epoch.
    voter.chain().reposted.lock().unwrap().insert(1);
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("close", 1)], "closed: the checkpoint challenged no longer stands");
}

#[tokio::test]
async fn a_revealed_voter_in_a_vote_without_a_quorum_neither_settles_others_nor_claims() {
    let (dir, url) = setup("vote-ending-no-quorum").await;
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]);
    *fake.time.lock().unwrap() = OPENED + 2 * PERIOD + 60;
    {
        // Inconclusive without a quorum, after a forfeit and a pool a quorum would have paid the revealed voters.
        let mut challenges = fake.challenges.lock().unwrap();
        let resolved = &mut challenges[0];
        (resolved.opening.status, resolved.opening.outcome, resolved.opening.quorum) = (RESOLVED, 3, false);
        (resolved.tally.payoutWeight, resolved.tally.forfeited, resolved.tally.pool) =
            (U256::from(100), U256::from(10), U256::from(5));
    }
    let silent = Address::repeat_byte(0xb1);
    let inside = Vote { counted: U256::from(100), answer: Answer::Inside as u8, ..Vote::default() };
    let unrevealed = Vote { counted: U256::from(500), ..Vote::default() };
    fake.votes.lock().unwrap().extend([((1, ours()), inside), ((1, silent), unrevealed)]);
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("settle", 1)], "its own commitment settled, and nothing more");
    assert_eq!(voter.chain().settled(), [ours()], "the silent commitment is not settled for a pool it does not pay");
    drop(voter.into_chain());
    assert!(tracked(&dir).is_empty(), "not followed further");
}
