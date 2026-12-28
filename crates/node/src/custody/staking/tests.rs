//! A mirror the engine refuses at the dispute's horizon applied nothing, its counted event included, so the poll stalls
//! with the window pending and the event is mirrored again on the next pass.

use alloy::primitives::B256;
use engine_core::Engine;
use engine_core::event::Event;
use engine_core::inputs::MirroredInput;
use engine_core::types::AccountId;
use tokio::sync::mpsc;

use super::{StakingEvent, StakingEventKind, mirror_one, rejection};
use crate::custody::stall::{PollError, Stall};
use crate::sequencer::Request;

const REFUSED: Event = Event::TraceHorizonRefused { horizon: 256, boundary: None };

#[test]
fn a_refusal_at_the_horizon_refuses_a_counted_mirror_and_an_uncounted_one_alike() {
    for counted in [true, false] {
        let why = rejection(&REFUSED, counted).expect("a refusal at the horizon applied nothing");
        assert!(why.contains("horizon"), "{why}");
    }
    assert!(rejection(&Event::AdminApplied, true).is_none());
}

#[tokio::test]
async fn a_counted_mirror_refused_at_the_horizon_stalls_the_poll_and_is_not_reported_mirrored() {
    let (tx, mut rx) = mpsc::channel(8);
    // A sequencer that has credited nothing and refuses every command at the horizon.
    let sequencer = tokio::spawn(async move {
        let engine = Engine::new();
        let mut submitted = 0;
        while let Some(request) = rx.recv().await {
            match request {
                Request::Query(read) => read(&engine),
                Request::Submit { reply, .. } => {
                    submitted += 1;
                    if let Some(reply) = reply {
                        let _ = reply.send(vec![REFUSED]);
                    }
                }
                _ => unreachable!("the mirror reads and submits only"),
            }
        }
        submitted
    });
    let event = StakingEvent {
        block: 12,
        block_hash: B256::repeat_byte(12),
        tx_hash: B256::repeat_byte(1),
        log_index: 0,
        kind: StakingEventKind::Staked { account: AccountId([7; 20]), amount: 100 },
    };
    let outcome = mirror_one(&tx, event, Some(MirroredInput { index: 1, time: 1_000 })).await;
    assert!(
        matches!(&outcome, Err(PollError::Stalled(Stall::Rejected(why))) if why.to_string().contains("horizon")),
        "{outcome:?}"
    );
    drop(tx);
    assert_eq!(sequencer.await.unwrap(), 1, "the mirror was sent once, and the poll stalls on it");
}
