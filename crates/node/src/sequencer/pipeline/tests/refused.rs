//! Tests the sequencer's answer to a compact refusal, in protocol version `V126` and later. The answer states which
//! allowance turned a record away, as it stood at the record's timestamp.

use std::time::Duration;

use engine_core::eip712::B256;
use engine_core::request_limits::{RefusedRequest, RequestKind, UNCREDITED_REFUSALS};
use engine_core::types::AccountId;
use tokio::sync::oneshot;

use super::{Gated, Verdict, released, silent};
use crate::clock::Clock;
use crate::sequencer::{Refused, Request};

impl Gated {
    /// Sends a compact record of an order from the never-credited account that `seed` sets, and returns the receiver
    /// of the sequencer's answer.
    async fn refuse(&self, seed: u8) -> oneshot::Receiver<Refused> {
        let account = AccountId([seed; 20]);
        let expires_at = self.clock.now_ms() + 60_000;
        let kind = RequestKind::Order;
        let record = RefusedRequest { account, signer: account, nonce: 0, expires_at, kind, digest: B256::ZERO };
        let (reply, answer) = oneshot::channel();
        self.tx.send(Request::Refuse { record, reply }).await.unwrap();
        answer
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_record_past_the_shared_allowance_is_answered_so_after_the_allowance_refills() {
    let node = Gated::start("pipeline-refused");
    // Each record from a never-credited account spends the part of the allowance that such accounts share.
    for seed in 1..=u8::try_from(UNCREDITED_REFUSALS.burst).unwrap() {
        let answer = node.refuse(seed).await;
        node.sync_started();
        node.permits.send(Verdict::Pass).unwrap();
        let answer = released(answer, "a record within the allowance is answered").await;
        assert!(matches!(answer, Refused::Logged(_)), "{answer:?}");
    }

    // The next record is past the allowance, so the sequencer logs nothing for it. Its answer goes out with a batch
    // whose sync is held.
    let held = node.tick().await;
    node.sync_started();
    let mut past = node.refuse(200).await;
    node.applied().await;
    assert!(silent(&mut past).await, "the answer waits for the held sync");

    // The allowance refills before the answer goes out. The answer still states that the shared part turned the record
    // away.
    node.clock.advance(Duration::from_secs(2));
    node.permits.send(Verdict::Pass).unwrap();
    released(held, "the held batch is released").await;
    let answer = released(past, "the record's answer goes out").await;
    assert!(matches!(answer, Refused::Past { wait_ms, shared: true } if wait_ms > 0), "{answer:?}");
}
