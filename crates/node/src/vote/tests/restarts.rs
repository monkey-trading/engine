//! What the voter keeps across a restart: the episodes an earlier run left open ended by what ends them in this one, a
//! commitment's reveal deadline, on disk before the commitment goes out and paged from though the chain stops reading
//! or the voter restarts in the outage, and a store bound to one vote contract, refused for another.

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use alloy::primitives::{Address, U256};

use crate::test_support::capture_alerts_and_resolutions;
use crate::vote::tests::fake::{CONTRACT, Fake, OPENED, PERIOD, challenge, ours};
use crate::vote::tests::voter::{coinbase, drained, open};
use crate::vote::tests::{BTC, TS, data_dir, prices, section};
use crate::vote::voter::Voter;
use crate::watch::availability::Account;

#[tokio::test]
async fn a_restarted_voter_ends_the_episodes_an_earlier_run_left_open() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let dir = data_dir("vote-restart-episodes", vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    let segment = dir.join("copy").join(crate::log::segment_name(1));
    let whole = std::fs::read(&segment).unwrap();
    // A line the catalog cannot parse fails the copy's step; the venue fails the decision; the escrow refuses to pay.
    std::fs::OpenOptions::new().append(true).open(&segment).unwrap().write_all(b"not a log line\n").unwrap();
    let failing = Arc::new(Mutex::new(true));
    let url = coinbase(failing.clone()).await;
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]);
    *fake.credit.lock().unwrap() = U256::from(10);
    *fake.escrow_refuses.lock().unwrap() = true;
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    let raised = drained(&mut alerts, "alert");
    for alert in ["vote_failed WARN copy", "vote_failed WARN 1 decide", "vote_failed WARN payout"] {
        assert!(raised.contains(&alert.to_owned()), "{alert} in {raised:?}");
    }
    // A run that keeps none of them in memory ends each as its step first succeeds.
    let fake = voter.into_chain();
    std::fs::write(&segment, whole).unwrap();
    *failing.lock().unwrap() = false;
    *fake.escrow_refuses.lock().unwrap() = false;
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("commit", 1), ("payout", 0)]);
    let ended = drained(&mut resolved, "alert_resolved");
    for end in ["vote_failed INFO copy", "vote_failed INFO 1 decide", "vote_failed INFO payout"] {
        assert!(ended.contains(&end.to_owned()), "{end} in {ended:?}");
    }
    // A reveal that lands at the next run's first poll ends the page an earlier run raised.
    *voter.chain().time.lock().unwrap() = OPENED + 2 * PERIOD - PERIOD / 4;
    *voter.chain().refuses.lock().unwrap() = true;
    voter.step().await;
    assert!(drained(&mut alerts, "alert").contains(&"vote_unrevealed ERROR 1".to_owned()));
    let fake = voter.into_chain();
    *fake.refuses.lock().unwrap() = false;
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    assert_eq!(voter.chain().calls().last(), Some(&("reveal", 1)));
    let ended = drained(&mut resolved, "alert_resolved");
    assert!(ended.contains(&"vote_unrevealed INFO 1".to_owned()), "{ended:?}");
}

#[tokio::test]
async fn an_abstention_an_earlier_run_raised_ends_when_this_run_reads_the_venue() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let dir = data_dir("vote-restart-abstained", vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    let failing = Arc::new(Mutex::new(true));
    let url = coinbase(failing.clone()).await;
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]);
    *fake.time.lock().unwrap() = OPENED + PERIOD - PERIOD / 10;
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    assert!(drained(&mut alerts, "alert").contains(&"vote_abstained WARN 1".to_owned()));
    let fake = voter.into_chain();
    *failing.lock().unwrap() = false;
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("commit", 1)]);
    assert!(drained(&mut resolved, "alert_resolved").contains(&"vote_abstained INFO 1".to_owned()));
}

#[tokio::test(start_paused = true)]
async fn an_unrevealed_commitment_pages_from_its_deadline_though_the_chain_stops_reading_and_after_a_restart() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    // The challenged quote is not the copy's, so the decision reads no venue: inside.
    let dir = data_dir("vote-restart-deadline", vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "101", TS)]);
    let mut voter = open(&dir, "http://127.0.0.1:9", fake);
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("commit", 1)]);
    // The chain stops reading right after the commitment lands, and stays down into the reveal window's last quarter.
    *voter.chain().unreadable.lock().unwrap() = true;
    tokio::time::advance(Duration::from_secs(2 * PERIOD - PERIOD / 4)).await;
    voter.step().await;
    let raised = drained(&mut alerts, "alert");
    assert!(raised.contains(&"vote_unrevealed ERROR 1".to_owned()), "{raised:?}");
    // Restarted in the outage, it reads no block, so it counts by the host's clock, which is past the fixtures' times.
    let fake = voter.into_chain();
    let mut voter = open(&dir, "http://127.0.0.1:9", fake);
    voter.step().await;
    let raised = drained(&mut alerts, "alert");
    assert!(raised.contains(&"vote_unrevealed ERROR 1".to_owned()), "{raised:?}");
}

#[tokio::test]
async fn a_store_kept_for_another_vote_contract_is_refused() {
    let dir = data_dir("vote-restart-contract", vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    let url = coinbase(Arc::new(Mutex::new(false))).await;
    let mut voter = open(&dir, &url, Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]));
    voter.step().await;
    let fake = voter.into_chain();
    // The same data directory, re-pointed at another PriceVote.
    let other = Address::repeat_byte(0xc1);
    let repointed = crate::vote::config::VoterSection { contract: other, ..section(&dir, CONTRACT, &url) };
    let account = Account::load(&repointed.key_file, 31_337).unwrap();
    let Err(e) = Voter::open(&repointed, &dir, account, fake) else { panic!("a store kept for another contract") };
    let message = format!("{e:#}");
    assert!(message.contains(&CONTRACT.to_string()) && message.contains(&other.to_string()), "{message}");
}

#[tokio::test]
async fn a_store_kept_for_another_staking_account_is_refused() {
    let dir = data_dir("vote-restart-account", vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    let url = coinbase(Arc::new(Mutex::new(false))).await;
    let mut voter = open(&dir, &url, Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]));
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("commit", 1)]);
    let fake = voter.into_chain();
    // The same data directory under another key: its commitments are the first account's to reveal.
    let other = Account::from_key(k256::ecdsa::SigningKey::from_slice(&[0x43; 32]).unwrap(), 31_337);
    let Err(e) = Voter::open(&section(&dir, CONTRACT, &url), &dir, other, fake) else {
        panic!("a store kept for another account")
    };
    let message = format!("{e:#}");
    assert!(message.contains(&ours().to_string()) && message.contains("staking account"), "{message}");
}

#[tokio::test]
async fn a_commitments_reveal_deadline_is_on_disk_before_the_commitment_goes_out() {
    let dir = data_dir("vote-restart-kept", vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    let url = coinbase(Arc::new(Mutex::new(false))).await;
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]);
    // What the voter's state file holds as the commitment is sent, which a crash right after it would leave.
    let (state, seen) = (dir.join("vote").join("state.json"), Arc::new(Mutex::new(None)));
    let kept = seen.clone();
    *fake.on_send.lock().unwrap() = Some(Box::new(move |input: &alloy::primitives::Bytes| {
        if <crate::vote::chain::commitCall as alloy::sol_types::SolCall>::abi_decode(input).is_ok() {
            let text = std::fs::read_to_string(&state).unwrap_or_default();
            let held = serde_json::from_str::<serde_json::Value>(&text).ok();
            *kept.lock().unwrap() = Some(held.is_some_and(|held| held["unrevealed"]["1"].is_object()));
        }
    }));
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("commit", 1)]);
    assert_eq!(*seen.lock().unwrap(), Some(true), "the deadline was kept as the commitment went out");
}
