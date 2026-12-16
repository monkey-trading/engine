//! The poster's check of an on-chain head it would freeze on: one whose ML-DSA half verifies freezes as before; a
//! forged one raises Critical `log_head_pq_invalid` once while it stands, freezes nothing and is not checked again,
//! and its episode ends when the chain's head moves on; one whose check cannot be read freezes nothing until a later
//! read shows it signed. A started poster ends an episode an earlier process opened once it stands on a head.

use std::time::Duration;

use alloy::primitives::B256;

use super::fake_chain::FakeChain;
use super::{spawn, spawn_with};
use crate::log_heads::Head;

fn named(lines: &[crate::alerts::AlertLine], name: &str, resolved: bool) -> usize {
    lines.iter().filter(|line| line.name == name && line.severity.is_some() != resolved).count()
}

#[tokio::test(start_paused = true)]
async fn a_forged_overtaking_head_freezes_nothing_and_is_reported_once() {
    let chain = FakeChain::new(Some(Head { seq: 9, link: B256::from([9; 32]) }));
    chain.forge(1, 9);
    let (_guard, mut router) = crate::alerts::capture_until_dropped();
    let (sequencer, mut from_poster) = tokio::sync::mpsc::channel(8);
    let (tx, task) = spawn_with(chain.clone(), Duration::from_secs(60), None, sequencer);
    tx.send_replace(Head { seq: 3, link: B256::from([3; 32]) });
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert!(!task.is_finished(), "the poster runs on");
    assert!(from_poster.try_recv().is_err(), "nothing is frozen");
    assert_eq!(chain.verdicts(), 1, "the forged head is checked once while it stands");
    let lines = router.take();
    assert_eq!(named(&lines, "log_head_pq_invalid", false), 1, "{lines:?}");
    assert_eq!(named(&lines, "log_rollback", false), 0, "{lines:?}");
    // The chain's head moves to one this log holds: the episode ends.
    chain.set_posted(Head { seq: 3, link: B256::from([3; 32]) });
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(named(&router.take(), "log_head_pq_invalid", true), 1);
    drop(tx);
    assert!(task.await.unwrap().is_ok());
}

#[tokio::test(start_paused = true)]
async fn a_forged_head_naming_another_prefix_freezes_nothing() {
    let chain = FakeChain::new(Some(Head { seq: 3, link: B256::from([9; 32]) }));
    chain.forge(1, 3);
    let (_guard, mut router) = crate::alerts::capture_until_dropped();
    let (tx, task) = spawn(chain.clone(), Duration::from_secs(60));
    tx.send_replace(Head { seq: 3, link: B256::from([3; 32]) });
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert!(!task.is_finished(), "the poster runs on");
    let lines = router.take();
    assert_eq!(named(&lines, "log_head_pq_invalid", false), 1, "{lines:?}");
    assert_eq!(named(&lines, "log_rollback", false), 0, "{lines:?}");
    drop(tx);
    assert!(task.await.unwrap().is_ok());
}

#[tokio::test(start_paused = true)]
async fn an_unreadable_check_freezes_nothing_until_a_read_shows_the_head_signed() {
    let chain = FakeChain::new(Some(Head { seq: 9, link: B256::from([9; 32]) }));
    chain.fail_next_verdicts(2);
    let (_guard, mut router) = crate::alerts::capture_until_dropped();
    let (sequencer, mut from_poster) = tokio::sync::mpsc::channel(8);
    let (tx, task) = spawn_with(chain.clone(), Duration::from_secs(60), None, sequencer);
    tx.send_replace(Head { seq: 3, link: B256::from([3; 32]) });
    let error = task.await.unwrap().unwrap_err();
    assert!(format!("{error:#}").contains("overtakes"), "{error:#}");
    assert_eq!(chain.verdicts(), 3, "two unreadable checks, then a signed head");
    assert!(matches!(from_poster.recv().await, Some(crate::sequencer::Request::Freeze)));
    let lines = router.take();
    assert!(named(&lines, "log_head_read_failed", false) >= 1, "{lines:?}");
    assert_eq!(named(&lines, "log_head_pq_invalid", false), 0, "{lines:?}");
}

/// A started poster does not know whether an earlier process left a `log_head_pq_invalid` episode open: the first
/// on-chain head it stands on, one this log holds, ends the epoch's, once.
#[tokio::test(start_paused = true)]
async fn a_started_poster_ends_an_earlier_episode_once_it_stands_on_a_head() {
    let chain = FakeChain::new(Some(Head { seq: 3, link: B256::from([3; 32]) }));
    let (_guard, mut router) = crate::alerts::capture_until_dropped();
    let (tx, task) = spawn(chain.clone(), Duration::from_secs(60));
    tx.send_replace(Head { seq: 3, link: B256::from([3; 32]) });
    tokio::time::sleep(Duration::from_secs(10)).await;
    let lines = router.take();
    assert_eq!(named(&lines, "log_head_pq_invalid", true), 1, "{lines:?}");
    assert_eq!(named(&lines, "log_head_pq_invalid", false), 0, "{lines:?}");
    drop(tx);
    assert!(task.await.unwrap().is_ok());
}

/// A forged head whose first check could not be read: the next read finds it forged and ends the read episode, though
/// every read after it skips the rest of the poster's read on the head.
#[tokio::test(start_paused = true)]
async fn a_forged_head_ends_the_read_episode_its_unreadable_check_opened() {
    let chain = FakeChain::new(Some(Head { seq: 9, link: B256::from([9; 32]) }));
    chain.forge(1, 9);
    chain.fail_next_verdicts(1);
    let (_guard, mut router) = crate::alerts::capture_until_dropped();
    let (tx, task) = spawn(chain.clone(), Duration::from_secs(60));
    tx.send_replace(Head { seq: 3, link: B256::from([3; 32]) });
    tokio::time::sleep(Duration::from_secs(10)).await;
    let lines = router.take();
    assert_eq!(named(&lines, "log_head_read_failed", false), 1, "{lines:?}");
    assert_eq!(named(&lines, "log_head_read_failed", true), 1, "{lines:?}");
    assert_eq!(named(&lines, "log_head_pq_invalid", false), 1, "{lines:?}");
    drop(tx);
    assert!(task.await.unwrap().is_ok());
}

/// A check of a forged head that reads ends the read episode only when no turn read failed: the poster skips the turn
/// read on a forged head, so a failed one stays open until a turn read goes through.
#[tokio::test]
async fn a_forged_head_leaves_a_failed_turn_reads_episode_open() {
    let key = crate::tee::EnclaveKey::test_key();
    let forged = Head { seq: 9, link: B256::from([9; 32]) };
    for (turn_failed, resolved) in [(true, 0), (false, 1)] {
        let chain = FakeChain::new(Some(forged));
        chain.forge(1, 9);
        let (_guard, mut router) = crate::alerts::capture_until_dropped();
        let (mut checks, mut read_failed) = (crate::log_heads::pq::Checks::default(), true);
        assert!(!checks.freezes_on(&chain, key.pq_public_key(), (1, forged), (&mut read_failed, turn_failed)).await);
        assert_eq!(read_failed, turn_failed, "turn read failed: {turn_failed}");
        assert_eq!(named(&router.take(), "log_head_read_failed", true), resolved, "turn read failed: {turn_failed}");
    }
}
