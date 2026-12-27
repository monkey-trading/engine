//! The loop reads only the copy the watcher has checked: nothing of a copy with no mark, an abstention once the commit
//! window nears its end, a decision kept for a copy since set aside and replaced decided afresh from the new one, and a
//! commitment that landed from a decision set aside so still revealed from it.

use std::sync::{Arc, Mutex};

use crate::standby::backfill::CHECKED;
use crate::test_support::capture_alerts_and_resolutions;
use crate::vote::chain::{Answer, commitment_of};
use crate::vote::store::Store;
use crate::vote::tests::fake::{Fake, OPENED, PERIOD, challenge, ours};
use crate::vote::tests::voter::{coinbase, drained, open};
use crate::vote::tests::{BTC, TS, data_dir, listing, mark_checked, prices, write_segment};

/// Sets the copy in `dir` aside, as the watcher does one that does not replay, and writes another whose seq 3 holds
/// Coinbase's BTC quote at `mid`, checked.
fn replace_copy(dir: &std::path::Path, mid: &str) {
    std::fs::rename(dir.join("copy"), dir.join("copy.refused")).unwrap();
    let entries = [
        listing(1, BTC, engine_core::types::AssetClass::Crypto),
        listing(2, crate::vote::tests::EUR, engine_core::types::AssetClass::Fx),
        prices(3, BTC, &[("coinbase", mid, TS, None)]),
    ];
    write_segment(&dir.join("copy"), 1, &entries);
    mark_checked(&dir.join("copy"));
}

#[tokio::test]
async fn a_copy_the_watcher_has_not_checked_is_read_for_nothing_and_near_the_end_the_voter_abstains() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let dir = data_dir("vote-copies-unchecked", vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    // Segments a cold start wrote before its replay checked them.
    std::fs::remove_file(dir.join("copy").join(CHECKED)).unwrap();
    let url = coinbase(Arc::new(Mutex::new(false))).await;
    let mut voter = open(&dir, &url, Fake::holding(vec![challenge(3, BTC, "coinbase", "100", TS)]));
    voter.step().await;
    assert!(voter.chain().calls().is_empty(), "nothing decided from unchecked bytes");
    assert_eq!(voter.catalog_through(), None, "nor any listing scanned");
    *voter.chain().time.lock().unwrap() = OPENED + PERIOD - PERIOD / 10;
    voter.step().await;
    assert!(voter.chain().calls().is_empty());
    assert_eq!(drained(&mut alerts, "alert"), ["vote_abstained WARN 1"], "this voter cannot look");
    // Checked, the copy is read and the commitment goes out before the window closes.
    mark_checked(&dir.join("copy"));
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("commit", 1)]);
    assert!(drained(&mut resolved, "alert_resolved").contains(&"vote_abstained INFO 1".to_owned()));
}

#[tokio::test]
async fn a_decision_kept_from_a_copy_since_replaced_is_decided_afresh_and_one_that_landed_is_still_revealed() {
    // The challenged quote is 99; the first copy holds 100 at seq 3, so names no such quote: inside.
    let dir = data_dir("vote-copies-replaced", vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    let url = coinbase(Arc::new(Mutex::new(false))).await;
    let fake = Fake::holding(vec![challenge(3, BTC, "coinbase", "99", TS)]);
    // The decision is kept, but the commitment is not sent: the estimate finds no majority.
    *fake.estimate_fails.lock().unwrap() = true;
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    let fake = voter.into_chain();
    let first = Store::open(&dir.join("vote")).unwrap().record(1).cloned().expect("kept");
    assert_eq!(first.decision.answer, Answer::Inside, "{}", first.decision.reason);
    // The watcher sets that copy aside and checks another, whose seq 3 holds the quote, 1% under the trades: outside.
    replace_copy(&dir, "99");
    let mut voter = open(&dir, &url, fake);
    voter.step().await;
    let fake = voter.into_chain();
    let second = {
        let store = Store::open(&dir.join("vote")).unwrap();
        let second = store.record(1).cloned().expect("decided afresh");
        assert_eq!(second.decision.answer, Answer::Outside, "{}", second.decision.reason);
        assert_eq!(store.aside(1).unwrap(), std::slice::from_ref(&first), "the first decision kept, set aside");
        second
    };
    let mut voter = open(&dir, &url, fake);
    // The first decision's commitment landed after all, though no poll's read showed it before the voter decided
    // afresh: in the reveal window, the commitment the chain holds is revealed from the record set aside.
    let held = commitment_of(1, ours(), first.decision.answer, first.salt);
    assert_ne!(held, commitment_of(1, ours(), second.decision.answer, second.salt));
    {
        let fake = voter.chain();
        let vote = crate::vote::chain::Vote {
            commitment: held,
            counted: alloy::primitives::U256::from(100),
            ..Default::default()
        };
        fake.votes.lock().unwrap().insert((1, ours()), vote);
        *fake.time.lock().unwrap() = OPENED + PERIOD + 60;
        *fake.estimate_fails.lock().unwrap() = false;
    }
    voter.step().await;
    assert_eq!(voter.chain().calls(), [("reveal", 1)]);
    assert_eq!(voter.chain().votes.lock().unwrap()[&(1, ours())].answer, Answer::Inside as u8);
}
