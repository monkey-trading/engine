//! A promotion's `verifyHead` is a call of the caller's account like any other: read before the account's send lock,
//! which the member's fallback fixer shares, and sent under it, so no other send of the account comes between it and
//! the promotion, and its failures raise `liveness_caller_unfunded` or `liveness_caller_send_failed`. A `verifyHead`
//! the chain refuses lets the promotion go at once; one whose send fails holds it for a heartbeat interval.

use std::sync::Arc;

use alloy::primitives::U256;
use alloy::sol_types::SolCall;

use super::pq::{chain, keys, signed_half};
use super::*;
use crate::liveness::fake::{DOMAIN, FakeChain, LOG_HEADS, SCHEDULE};
use crate::log_heads::pq::verifyHeadCall;

/// A poll's wait at the fake chain's 60 s interval, four reads to it, and a little over.
const POLLS: std::time::Duration = std::time::Duration::from_secs(16);

/// A caller whose promotion is due, the slot marked so no witness goes out, and the epoch's verified head another than
/// its newest, whose half verifies.
fn caller() -> Caller<Arc<FakeChain>, Sent> {
    let chain = chain(Some(signed_half()));
    chain.set(|state| {
        state.verified = (3, 0);
        state.due_at = state.time;
        state.marked.0 = state.time / 60;
    });
    Caller {
        chain,
        sending: Sent::default(),
        domain: DOMAIN,
        copy: Copy::default(),
        min_balance: U256::ZERO,
        poll: TEST_POLL,
        clock: Arc::new(crate::clock::test_clock::TestClock::at(0)),
        sends: Arc::default(),
        keys: keys(),
    }
}

/// Where each call `sent` holds goes: `verifyHead` or a promotion.
fn sent_calls(sent: &Sent) -> Vec<&'static str> {
    let promote = crate::liveness::chain::promoteCall::SELECTOR;
    let calls = sent.calls.lock().unwrap().clone();
    let name = |(to, data): &(alloy::primitives::Address, Vec<u8>)| {
        if *to == LOG_HEADS && data.starts_with(&verifyHeadCall::SELECTOR) {
            Some("verifyHead")
        } else if *to == SCHEDULE && data.starts_with(&promote) {
            Some("promote")
        } else {
            None
        }
    };
    calls.iter().filter_map(name).collect()
}

/// The lines `lines` holds of `name`: those raised and those resolved.
fn named(lines: &[crate::alerts::AlertLine], name: &str) -> (usize, usize) {
    let count = |resolved: bool| lines.iter().filter(|l| l.name == name && l.severity.is_some() != resolved).count();
    (count(false), count(true))
}

/// While another send of the account holds its lock, as the fallback fixer's does, no `verifyHead` goes out; once it
/// is released, `verifyHead` and the promotion go out together.
#[tokio::test(start_paused = true)]
async fn verify_head_waits_for_the_accounts_send_lock() {
    let caller = caller();
    let sent = caller.sending.clone();
    let held = caller.sends.clone().lock_owned().await;
    let task = tokio::spawn(caller.run());
    tokio::time::sleep(POLLS * 2).await;
    assert!(sent_calls(&sent).is_empty(), "nothing goes out while the lock is held");
    drop(held);
    tokio::time::sleep(POLLS).await;
    task.abort();
    assert_eq!(sent_calls(&sent)[..2], ["verifyHead", "promote"]);
}

/// The `verifyHead` call is read before the account's send lock is taken, so slow chain reads hold no send of the
/// fallback fixer back.
#[tokio::test(start_paused = true)]
async fn reading_the_verify_head_call_holds_no_send_lock() {
    let caller = caller();
    caller.chain.set(|state| state.latency = std::time::Duration::from_secs(5));
    let (sent, sends) = (caller.sending.clone(), caller.sends.clone());
    let task = tokio::spawn(caller.run());
    let mut held = 0;
    for _ in 0..120 {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        held += usize::from(sends.try_lock().is_err());
    }
    task.abort();
    assert!(sent_calls(&sent).contains(&"verifyHead"), "verifyHead goes out");
    assert_eq!(held, 0, "no chain read held the lock");
}

/// A `verifyHead` that fails for funds raises `liveness_caller_unfunded` once, which a balance at the minimum does not
/// end while the calls still fail for funds, and which ends once a `verifyHead` goes out.
#[tokio::test(start_paused = true)]
async fn a_verify_head_short_of_funds_pages_the_unfunded_episode_until_one_goes_out() {
    let (_guard, mut router) = crate::alerts::capture_until_dropped();
    let caller = caller();
    let sent = caller.sending.clone();
    sent.fails.lock().unwrap().push((
        LOG_HEADS,
        verifyHeadCall::SELECTOR,
        "insufficient funds for gas * price + value",
    ));
    let task = tokio::spawn(caller.run());
    tokio::time::sleep(POLLS * 3).await;
    assert_eq!(named(&router.take(), "liveness_caller_unfunded"), (1, 0), "raised once, and kept open");
    assert!(sent_calls(&sent).is_empty(), "and the promotion waits");
    sent.fails.lock().unwrap().clear();
    tokio::time::sleep(POLLS).await;
    task.abort();
    assert_eq!(named(&router.take(), "liveness_caller_unfunded"), (0, 1), "a call that goes out ends it");
}

/// A `verifyHead` send that fails otherwise raises `liveness_caller_send_failed` once, which the next that goes out
/// ends.
#[tokio::test(start_paused = true)]
async fn a_failed_verify_head_send_pages_the_send_episode() {
    let (_guard, mut router) = crate::alerts::capture_until_dropped();
    let caller = caller();
    let sent = caller.sending.clone();
    sent.fails.lock().unwrap().push((LOG_HEADS, verifyHeadCall::SELECTOR, "nonce too low"));
    let task = tokio::spawn(caller.run());
    tokio::time::sleep(POLLS * 3).await;
    assert_eq!(named(&router.take(), "liveness_caller_send_failed"), (1, 0));
    sent.fails.lock().unwrap().clear();
    tokio::time::sleep(POLLS).await;
    task.abort();
    assert_eq!(named(&router.take(), "liveness_caller_send_failed"), (0, 1));
}

/// A `verifyHead` the chain's estimate refuses, as for a half that does not verify, leaves the verified head standing:
/// the promotion goes at once.
#[tokio::test(start_paused = true)]
async fn a_refused_verify_head_lets_the_promotion_go_at_once() {
    let caller = caller();
    let sent = caller.sending.clone();
    sent.refuses.lock().unwrap().push((LOG_HEADS, verifyHeadCall::SELECTOR));
    let task = tokio::spawn(caller.run());
    tokio::time::sleep(POLLS).await;
    task.abort();
    assert_eq!(sent_calls(&sent).first(), Some(&"promote"), "the promotion goes at the first poll");
}

/// A `verifyHead` whose send fails holds the promotion until the failures have lasted a heartbeat interval of chain
/// time.
#[tokio::test(start_paused = true)]
async fn a_failed_verify_head_send_holds_the_promotion_for_a_heartbeat_interval() {
    let caller = caller();
    let chain = caller.chain.clone();
    let sent = caller.sending.clone();
    sent.fails.lock().unwrap().push((LOG_HEADS, verifyHeadCall::SELECTOR, "nonce too low"));
    let task = tokio::spawn(caller.run());
    tokio::time::sleep(POLLS * 2).await;
    assert!(sent_calls(&sent).is_empty(), "the promotion waits while the send fails");
    chain.set(|state| state.time += state.interval);
    tokio::time::sleep(POLLS).await;
    task.abort();
    assert!(sent_calls(&sent).contains(&"promote"), "and goes a heartbeat interval after the first failure");
}
