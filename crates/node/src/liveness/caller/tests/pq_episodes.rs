//! A member's caller around the chain head's ML-DSA half: a promotion waits for the newest head's verification within
//! a heartbeat interval from its own first failure, the stream's half goes to `verifyHead` only when it is the posted
//! one, a check that stays unreadable pages Warning `liveness_head_unchecked` until one reads, and the first head it
//! stands on after a start ends a `log_head_pq_invalid` episode an earlier process left open.

use std::sync::Arc;

use alloy::primitives::{B256, U256};
use alloy::sol_types::SolCall;

use super::pq::{chain, keys, signed_half};
use super::*;
use crate::liveness::fake::{DOMAIN, FakeChain};
use crate::log_heads::pq::verifyHeadCall;

/// A poll's wait at the fake chain's 60 s interval, four reads to it, and a little over.
const POLLS: std::time::Duration = std::time::Duration::from_secs(16);

fn caller(chain: Arc<FakeChain>, copy: Copy) -> Caller<Arc<FakeChain>, Sent> {
    Caller {
        chain,
        sending: Sent::default(),
        domain: DOMAIN,
        copy,
        min_balance: U256::ZERO,
        poll: TEST_POLL,
        clock: Arc::new(crate::clock::test_clock::TestClock::at(0)),
        sends: Arc::default(),
        keys: keys(),
    }
}

/// The calls `sent` holds to `to` starting with `selector`.
fn calls_to(sent: &Sent, to: alloy::primitives::Address, selector: [u8; 4]) -> Vec<Vec<u8>> {
    let calls = sent.calls.lock().unwrap().clone();
    calls.into_iter().filter(|(at, data)| *at == to && data.starts_with(&selector)).map(|(_, data)| data).collect()
}

fn promotions(sent: &Sent) -> usize {
    calls_to(sent, crate::liveness::fake::SCHEDULE, crate::liveness::chain::promoteCall::SELECTOR).len()
}

/// A due promotion whose newest head's half no provider shows waits, and goes on from the verified head once the
/// failures have lasted a heartbeat interval of chain time.
#[tokio::test(start_paused = true)]
async fn a_promotion_waits_a_heartbeat_interval_for_the_newest_heads_verification() {
    let chain = chain(None);
    chain.set(|state| {
        state.verified = (3, 0);
        state.due_at = state.time;
    });
    let caller = caller(chain.clone(), Copy::default());
    let sent = caller.sending.clone();
    let task = tokio::spawn(caller.run());
    tokio::time::sleep(POLLS * 2).await;
    assert_eq!(promotions(&sent), 0, "the promotion waits while the newest head's half is unread");
    chain.set(|state| state.time += state.interval);
    tokio::time::sleep(POLLS).await;
    task.abort();
    assert!(promotions(&sent) > 0, "and goes on a heartbeat interval after the first failure");
    assert!(calls_to(&sent, crate::liveness::fake::LOG_HEADS, verifyHeadCall::SELECTOR).is_empty());
}

/// The wait counts from the first failure for the promotion due now: a poll that decides no promotion clears it, so a
/// promotion due again later in the epoch waits a heartbeat interval from its own first failure.
#[tokio::test(start_paused = true)]
async fn a_promotion_due_again_waits_from_its_own_first_failure() {
    let chain = chain(None);
    chain.set(|state| {
        state.verified = (3, 0);
        state.due_at = state.time;
    });
    let caller = caller(chain.clone(), Copy::default());
    let sent = caller.sending.clone();
    let task = tokio::spawn(caller.run());
    tokio::time::sleep(POLLS).await;
    chain.set(|state| {
        state.due_at = u64::MAX;
        state.time += state.interval;
    });
    tokio::time::sleep(POLLS).await;
    chain.set(|state| state.due_at = state.time);
    tokio::time::sleep(POLLS).await;
    assert_eq!(promotions(&sent), 0, "the promotion due again waits though the first failure was an interval ago");
    chain.set(|state| state.time += state.interval);
    tokio::time::sleep(POLLS).await;
    task.abort();
    assert!(promotions(&sent) > 0, "and goes on a heartbeat interval after its own first failure");
}

/// A held head can repeat another's seq and link with another half: the stream's half goes to `verifyHead` only when
/// its hash is the stored one, else the half the head's log carries does.
#[tokio::test(start_paused = true)]
async fn verify_head_takes_the_streams_half_only_when_it_is_the_posted_one() {
    let posted = signed_half();
    let chain = chain(Some(posted.clone()));
    chain.set(|state| {
        state.verified = (3, 0);
        state.due_at = state.time;
    });
    let copy = Copy::default();
    let mut streamed = signed(1, 4);
    streamed.head.head.link = B256::from(U256::from(4));
    streamed.pq_signature = engine_wire::encode_pq_signature(&[0x5b; engine_wire::PQ_SIGNATURE_BYTES]);
    copy.signed_head(streamed);
    let caller = caller(chain, copy);
    let sent = caller.sending.clone();
    let task = tokio::spawn(caller.run());
    tokio::time::sleep(TEST_POLL * 4).await;
    task.abort();
    let verify = calls_to(&sent, crate::liveness::fake::LOG_HEADS, verifyHeadCall::SELECTOR);
    let call = verifyHeadCall::abi_decode(verify.first().expect("verifyHead is sent")).unwrap();
    assert_eq!(call.pqSignature.to_vec(), posted, "the posted half, not the stream's");
}

/// An unreadable check pages `liveness_head_unchecked` once it persists, and a check that reads ends it.
#[tokio::test(start_paused = true)]
async fn an_unreadable_check_pages_once_it_persists_and_resolves_on_a_read() {
    let (_guard, mut router) = crate::alerts::capture_until_dropped();
    let chain = chain(None);
    let task = tokio::spawn(caller(chain.clone(), Copy::default()).run());
    tokio::time::sleep(POLLS * 3).await;
    let named = |lines: &[crate::alerts::AlertLine], resolved: bool| {
        lines.iter().filter(|l| l.name == "liveness_head_unchecked" && l.severity.is_some() != resolved).count()
    };
    let lines = router.take();
    assert_eq!((named(&lines, false), named(&lines, true)), (1, 0), "{lines:?}");
    chain.set(|state| state.pq.3 = Some(signed_half()));
    chain.set(|state| state.pq.2 = alloy::primitives::keccak256(signed_half()));
    tokio::time::sleep(POLLS).await;
    task.abort();
    let lines = router.take();
    assert_eq!((named(&lines, false), named(&lines, true)), (0, 1), "{lines:?}");
}

/// The first chain head a started caller stands on ends a `log_head_pq_invalid` episode an earlier process opened,
/// once.
#[tokio::test(start_paused = true)]
async fn a_started_caller_ends_an_earlier_episode_once_it_stands_on_a_head() {
    let (_guard, mut router) = crate::alerts::capture_until_dropped();
    let task = tokio::spawn(caller(chain(Some(signed_half())), Copy::default()).run());
    tokio::time::sleep(TEST_POLL * 6).await;
    task.abort();
    let lines = router.take();
    let resolved = lines.iter().filter(|l| l.name == "log_head_pq_invalid" && l.severity.is_none()).count();
    assert_eq!(resolved, 1, "{lines:?}");
}
