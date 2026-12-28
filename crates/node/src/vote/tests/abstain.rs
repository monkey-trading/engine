//! A voter that cannot read a quote's venue abstains: with no `[vote.sources]` section for it, or with reads of it that
//! fail to the commit window's last tenth, it commits nothing, keeps why for `engine vote --show`, raises
//! `vote_abstained` once, and ends it when it reads the venue after all or stops following the challenge.

use std::sync::{Arc, Mutex};

use crate::test_support::capture_alerts_and_resolutions;
use crate::vote::store::{Store, show};
use crate::vote::tests::fake::{Fake, OPENED, PERIOD, challenge};
use crate::vote::tests::voter::{coinbase, drained, open};
use crate::vote::tests::{BTC, TS, data_dir, prices, tracked};

#[tokio::test]
async fn a_voter_with_no_section_for_the_venue_abstains_commits_nothing_and_keeps_why() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let dir = data_dir("vote-abstain-keyless", vec![prices(3, BTC, &[("kraken", "100", TS, None)])]);
    let url = coinbase(Arc::new(Mutex::new(false))).await;
    let mut voter = open(&dir, &url, Fake::holding(vec![challenge(3, BTC, "kraken", "100", TS)]));
    voter.step().await;
    voter.step().await;
    assert_eq!(drained(&mut alerts, "alert"), ["vote_abstained WARN 1"], "raised once");
    // Into the commit window's last tenth, then past its end: never a commitment.
    *voter.chain().time.lock().unwrap() = OPENED + PERIOD - PERIOD / 10;
    voter.step().await;
    *voter.chain().time.lock().unwrap() = OPENED + PERIOD;
    voter.step().await;
    assert!(voter.chain().calls().is_empty(), "nothing committed");
    assert!(drained(&mut alerts, "alert").is_empty(), "nothing raised again");
    let shown = show(&dir.join("vote"), 1).unwrap();
    assert!(shown.contains("\"abstained\": true") && shown.contains("[vote.sources.kraken]"), "{shown}");
    // The voter still resolves the challenge, then stops following it, which ends the alert.
    *voter.chain().time.lock().unwrap() = OPENED + 2 * PERIOD;
    voter.step().await;
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("resolve", 1)]);
    let ended = drained(&mut resolved, "alert_resolved");
    assert!(ended.contains(&"vote_abstained INFO 1".to_owned()), "{ended:?}");
    drop(voter.into_chain());
    assert!(tracked(&dir).is_empty(), "not followed further");
}

#[tokio::test]
async fn a_voter_whose_reads_fail_to_the_commit_windows_last_tenth_abstains_and_commits_once_they_answer() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let dir = data_dir("vote-abstain-failing", vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    let failing = Arc::new(Mutex::new(true));
    let url = coinbase(failing.clone()).await;
    // The second challenge's commit window ends ten minutes after the first's.
    let mut later = challenge(3, BTC, "coinbase", "100", TS);
    later.opening.commitEnds += 600;
    let mut voter = open(&dir, &url, Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS), later]));
    voter.step().await;
    assert_eq!(drained(&mut alerts, "alert"), ["vote_failed WARN 1 decide", "vote_failed WARN 2 decide"]);
    // In both windows' last tenth, the venue still failing: each abstains, raised once.
    *voter.chain().time.lock().unwrap() = OPENED + PERIOD - PERIOD / 10 + 600;
    voter.step().await;
    voter.step().await;
    assert_eq!(drained(&mut alerts, "alert"), ["vote_abstained WARN 1", "vote_abstained WARN 2"]);
    assert!(voter.chain().calls().is_empty(), "no inconclusive commitment for want of a read");
    // The first window closes uncommitted; the venue answers inside the second's, which then commits.
    *voter.chain().time.lock().unwrap() = OPENED + PERIOD;
    *failing.lock().unwrap() = false;
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("commit", 2)], "the first never commits");
    let ended = drained(&mut resolved, "alert_resolved");
    assert!(ended.contains(&"vote_abstained INFO 2".to_owned()), "{ended:?}");
    assert!(!ended.contains(&"vote_abstained INFO 1".to_owned()), "{ended:?}");
    drop(voter.into_chain());
    let store = Store::open(&dir.join("vote")).unwrap();
    let (first, second) = (&store.record(1).unwrap().decision, &store.record(2).unwrap().decision);
    assert!(first.abstained && first.reason.contains("did not answer"), "{}", first.reason);
    assert!(!second.abstained, "decided afresh once the venue answered: {}", second.reason);
}
