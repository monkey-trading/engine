//! A resolution, close or settlement another caller lands first, so the voter's own reverts after its estimate passed:
//! done once a fresh read shows the challenge no longer open or the commitment settled, with nothing warned. A call that
//! reverts, or whose receipt is not seen in the voter's wait, still takes its nonce: the poll's next call is signed at
//! the one after it.

use std::sync::{Arc, Mutex};

use alloy::primitives::{Address, U256};

use crate::test_support::capture_alerts_and_resolutions;
use crate::vote::chain::{Answer, CLOSED, RESOLVED, Vote};
use crate::vote::tests::fake::{Fake, OPENED, PERIOD, challenge, ours};
use crate::vote::tests::voter::{coinbase, drained, open};
use crate::vote::tests::{BTC, TS, data_dir, prices, tracked};

#[tokio::test]
async fn a_resolution_or_a_close_another_caller_lands_first_is_done() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let dir = data_dir("vote-rivals-end", vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    let url = coinbase(Arc::new(Mutex::new(false))).await;
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS), challenge(3, BTC, "coinbase", "100", TS)]);
    // Past the reveal window the first is resolved; the second's checkpoint is struck, so it is closed. The chain
    // refuses both for two polls, one short of a warning.
    *fake.time.lock().unwrap() = OPENED + 2 * PERIOD;
    fake.struck.lock().unwrap().insert(2);
    *fake.refuses.lock().unwrap() = true;
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    voter.step().await;
    assert!(voter.chain().calls().is_empty());
    // Then each is sent, but another caller's lands just before the voter's: that is no third refusal.
    *voter.chain().refuses.lock().unwrap() = false;
    *voter.chain().rival.lock().unwrap() = 2;
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("resolve", 1), ("close", 2)], "each sent, and each reverted");
    let statuses: Vec<u8> = voter.chain().challenges.lock().unwrap().iter().map(|c| c.opening.status).collect();
    assert_eq!(statuses, [RESOLVED, CLOSED], "by the other caller");
    voter.step().await;
    assert!(drained(&mut alerts, "alert").is_empty(), "nothing warned: each was done by another caller");
    assert_eq!(*voter.chain().nonces.lock().unwrap(), [0, 1], "the close at the nonce after the reverted resolution");
    drop(voter.into_chain());
    assert!(tracked(&dir).is_empty(), "both followed to their end");
}

#[tokio::test]
async fn a_call_whose_receipt_is_not_seen_in_the_wait_still_takes_its_nonce() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let dir = data_dir("vote-rivals-unseen", vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    let url = coinbase(Arc::new(Mutex::new(false))).await;
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS), challenge(3, BTC, "coinbase", "100", TS)]);
    // Past both reveal windows; the first resolution takes effect, but its receipt is not seen in the voter's wait.
    *fake.time.lock().unwrap() = OPENED + 2 * PERIOD;
    *fake.unseen.lock().unwrap() = 1;
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("resolve", 1), ("resolve", 2)]);
    assert_eq!(*voter.chain().nonces.lock().unwrap(), [0, 1], "the second at the nonce after the unseen first");
    assert!(drained(&mut alerts, "alert").is_empty(), "the first resolution is done, as a fresh read shows");
}

#[tokio::test]
async fn a_settlement_another_caller_lands_first_is_done() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let dir = data_dir("vote-rivals-settle", vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    let url = coinbase(Arc::new(Mutex::new(false))).await;
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]);
    *fake.time.lock().unwrap() = OPENED + 2 * PERIOD + 60;
    {
        // Rejected: the voter inside, and an outside loser whose slash pays the voter's pool.
        let mut challenges = fake.challenges.lock().unwrap();
        let opening = &mut challenges[0].opening;
        (opening.status, opening.outcome, opening.quorum) = (RESOLVED, 2, true);
        challenges[0].tally.payoutWeight = U256::from(100);
    }
    let loser = Address::repeat_byte(0xa1);
    let vote =
        |counted: u64, answer: Answer| Vote { counted: U256::from(counted), answer: answer as u8, ..Vote::default() };
    let votes = [((1, ours()), vote(100, Answer::Inside)), ((1, loser), vote(200, Answer::Outside))];
    fake.votes.lock().unwrap().extend(votes);
    // Another caller settles the voter's own commitment, then the loser's, each just before the voter does.
    *fake.rival.lock().unwrap() = 2;
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    assert_eq!(voter.chain().settled(), [ours(), loser], "each sent, and each reverted");
    voter.step().await;
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("settle", 1), ("settle", 1), ("claim", 1)], "the pool claimed once whole");
    assert_eq!(*voter.chain().nonces.lock().unwrap(), [0, 1, 2], "each at the nonce after the one before");
    assert!(drained(&mut alerts, "alert").is_empty(), "nothing warned: each settlement was done by another caller");
    drop(voter.into_chain());
    assert!(tracked(&dir).is_empty());
}
