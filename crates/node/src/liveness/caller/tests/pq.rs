//! A member's caller checks the chain's head before its copy records it as seen: one whose ML-DSA half, read from its
//! log, verifies under the key the member holds for the vault's signer is recorded; a forged one is not, and raises
//! Critical `log_head_pq_invalid` once; one the member holds no key for, or whose post no provider returns, waits. A
//! promotion first makes the chain's newest head the epoch's verified head when it is not.

use std::sync::Arc;

use alloy::primitives::{B256, U256, keccak256};
use alloy::sol_types::SolCall;
use engine_core::types::AccountId;

use super::*;
use crate::liveness::fake::{ChainState, DOMAIN, FakeChain};
use crate::log_heads::Head;
use crate::log_heads::pq::verifyHeadCall;
use crate::tee::EnclaveKey;

/// The stored head's digest the tests sign over.
const DIGEST: [u8; 32] = [0x6d; 32];

/// A chain whose epoch 1 head at seq 4 names the test key's PQ id, with `half` as the ML-DSA half its post carried.
pub(super) fn chain(half: Option<Vec<u8>>) -> Arc<FakeChain> {
    let key = EnclaveKey::test_key();
    let id = B256::from(key.pq_public_key().key_id());
    let hash = half.as_deref().map_or(B256::ZERO, keccak256);
    let pq = (id, B256::from(DIGEST), hash, half);
    Arc::new(FakeChain::new(ChainState { epoch: 1, head: (4, 1_000, 0), pq, ..Default::default() }))
}

/// The test key's ML-DSA half over the stored head's digest.
pub(super) fn signed_half() -> Vec<u8> {
    crate::log_heads::pq_bytes(&EnclaveKey::test_key().sign_pq(DIGEST).unwrap()).unwrap()
}

/// A copy holding another link at seq 4 than the chain's head names, so recording the chain's head as seen shows as a
/// conflict under epoch 1.
fn copy() -> Copy {
    let copy = Copy::default();
    let held = Head { seq: 4, link: B256::repeat_byte(0xee) };
    copy.linked(held.seq, held.link, None);
    copy.durable(held, None);
    copy
}

/// The keys a member holds for the fake chain's signer, 0x51…51: the test key's ML-DSA key.
pub(super) fn keys() -> crate::standby::HeldKeys {
    let key = EnclaveKey::test_key().pq_public_key().clone();
    crate::standby::operator_key::held_for_test(AccountId([0x51; 20]), key)
}

fn caller(chain: Arc<FakeChain>, copy: Copy, keys: crate::standby::HeldKeys) -> Caller<Arc<FakeChain>, Sent> {
    Caller {
        chain,
        sending: Sent::default(),
        domain: DOMAIN,
        copy,
        min_balance: U256::ZERO,
        poll: TEST_POLL,
        clock: Arc::new(crate::clock::test_clock::TestClock::at(0)),
        sends: Arc::default(),
        keys,
    }
}

async fn run(caller: Caller<Arc<FakeChain>, Sent>) {
    let task = tokio::spawn(caller.run());
    tokio::time::sleep(TEST_POLL * 4).await;
    task.abort();
}

#[tokio::test(start_paused = true)]
async fn a_chain_head_whose_ml_dsa_half_verifies_is_recorded() {
    let copy = copy();
    run(caller(chain(Some(signed_half())), copy.clone(), keys())).await;
    assert_eq!(copy.conflicted(1), Some(4), "the chain's head is recorded, and conflicts with the copy");
}

#[tokio::test(start_paused = true)]
async fn a_forged_chain_head_is_not_recorded_and_is_reported_once() {
    let copy = copy();
    let (_guard, mut router) = crate::alerts::capture_until_dropped();
    let forged = vec![0x5a; engine_wire::PQ_SIGNATURE_BYTES];
    run(caller(chain(Some(forged)), copy.clone(), keys())).await;
    assert_eq!(copy.conflicted(1), None, "a forged head says nothing");
    assert!(copy.status(1).is_ok(), "and the copy still confirms");
    let raised = router.take().iter().filter(|l| l.name == "log_head_pq_invalid" && l.severity.is_some()).count();
    assert_eq!(raised, 1, "reported once while it stands");
}

#[tokio::test(start_paused = true)]
async fn a_chain_head_waits_with_no_key_held_or_no_post_returned() {
    for (half, keys) in [(Some(signed_half()), crate::standby::HeldKeys::default()), (None, keys())] {
        let copy = copy();
        let (_guard, mut router) = crate::alerts::capture_until_dropped();
        run(caller(chain(half), copy.clone(), keys)).await;
        assert_eq!(copy.conflicted(1), None, "nothing is recorded until a check reads");
        assert!(router.take().iter().all(|line| line.name != "log_head_pq_invalid"), "and nothing is reported");
    }
}

/// The stream's signed head is the chain's post, its digest and its half's hash the ones `LogHeads` stored: its pair was
/// checked as it arrived, so no half is read from the head's log, which no provider here returns, under a key the
/// member does not hold.
#[tokio::test(start_paused = true)]
async fn the_streams_signed_head_is_recorded_with_no_read() {
    let copy = copy();
    let (_guard, mut router) = crate::alerts::capture_until_dropped();
    let chain = chain(None);
    let half = crate::log_heads::pq_bytes(&super::pq_signature()).unwrap();
    let mut streamed = signed(1, 4);
    streamed.head.head.link = B256::from(U256::from(4));
    let digest = streamed.head.digest(DOMAIN.standby.chain_id, DOMAIN.standby.vault, 1);
    chain.set(|state| state.pq = (state.pq.0, B256::from(digest), keccak256(&half), None));
    copy.signed_head(streamed);
    run(caller(chain, copy.clone(), crate::standby::HeldKeys::default())).await;
    assert_eq!(copy.conflicted(1), Some(4));
    let unchecked = router.take().into_iter().filter(|line| line.name == "liveness_head_unchecked");
    assert_eq!(unchecked.filter(|line| line.severity.is_some()).count(), 0, "the check read nothing");
}

/// A promotion's caller first sends `verifyHead` with the newest head's posted half when the verified head is
/// another, and sends the promotion alone when it is the newest.
#[tokio::test(start_paused = true)]
async fn a_promotion_first_makes_the_newest_head_the_verified_one() {
    // ML-DSA signing is hedged: one half, read back from the chain's post.
    let half = signed_half();
    for (verified, expected) in [((3, 0), 2), ((4, 0), 1)] {
        let chain = chain(Some(half.clone()));
        chain.set(|state| {
            state.verified = verified;
            state.due_at = state.time;
        });
        let caller = caller(chain, Copy::default(), keys());
        let sent = caller.sending.clone();
        run(caller).await;
        let calls = sent.calls.lock().unwrap().clone();
        let promotions = calls.iter().position(|(to, data)| {
            *to == crate::liveness::fake::SCHEDULE && data.starts_with(&crate::liveness::chain::promoteCall::SELECTOR)
        });
        let verify = calls.iter().position(|(to, data)| {
            *to == crate::liveness::fake::LOG_HEADS && data.starts_with(&verifyHeadCall::SELECTOR)
        });
        let first = promotions.expect("a promotion is sent");
        match expected {
            2 => {
                let at = verify.expect("verifyHead is sent");
                assert!(at < first, "verifyHead comes before the promotion");
                let call = verifyHeadCall::abi_decode(&calls[at].1).unwrap();
                assert_eq!((call.epoch, call.pqSignature.to_vec()), (1, half.clone()), "the posted half");
            }
            _ => assert_eq!(verify, None, "the newest head is the verified one already"),
        }
    }
}
