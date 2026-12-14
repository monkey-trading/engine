//! A custody quorum lost for a moment, for want of providers answering, does not refuse a take: each
//! read the holder and the successor make before the keys go is made again within a bound. Providers
//! that answer and disagree still refuse it at once, and so does a loss that outlasts the bound.

use super::*;

use std::sync::atomic::Ordering;

use super::assignment::logged;
use super::turns::Logged;
use crate::handover::assigned::tests::Loss;
use crate::secrets::tests::operator_key;

/// Every read of the fakes loses its quorum as `loss` says.
fn lose(exchange: &Exchange, loss: Loss) {
    *exchange.assignments.blips.loss.lock().unwrap() = loss;
    *exchange.majority.blips.loss.lock().unwrap() = loss;
}

fn attempts(exchange: &Exchange) -> usize {
    exchange.assignments.blips.attempts.load(Ordering::SeqCst) + exchange.majority.blips.attempts.load(Ordering::SeqCst)
}

#[tokio::test]
async fn a_take_whose_every_assignment_read_loses_its_quorum_once_still_hands_over() {
    let (engine, _run, turn, key, boundary) = logged("handover-blip-skip-log");
    let mut exchange = Exchange::start_logged("handover-blip-skip", Some(engine.clone())).await;
    exchange.draw_other(turn, key, boundary);
    exchange.reach(boundary + 600_000);
    exchange.assignments.set(Some(exchange.skip_to_successor(turn, key, 1, 11)));
    lose(&exchange, Loss::OnceEach);
    let head = write_log_tail(&exchange.successor_log, 9, &exchange.old.enclave_key().unwrap());
    let answer = exchange.answer_drain(Ok(head));
    let store = exchange.take_bound().await.expect("the take rode out each read's lost quorum");
    assert_eq!(store.release(), exchange.upgrade());
    assert_eq!(answer.await.unwrap(), 1, "sequencing stopped once");
    // Five reads, each lost once, then read again.
    assert_eq!(exchange.assignments.reads.load(Ordering::SeqCst), 10);
}

#[tokio::test]
async fn a_take_whose_turn_and_release_reads_lose_their_quorum_once_still_hands_over() {
    let logged = Logged::start("handover-blip-turn-log");
    let mut exchange = Exchange::start_logged("handover-blip-turn", Some(logged.engine.clone())).await;
    exchange.schedule_successor(logged.turn, logged.key, logged.boundary);
    exchange.reach(logged.boundary);
    lose(&exchange, Loss::OnceEach);
    let head = write_log_tail(&exchange.successor_log, 9, &exchange.old.enclave_key().unwrap());
    let answer = exchange.answer_drain(Ok(head));
    let store = exchange.take().await.expect("the take rode out each read's lost quorum");
    assert_eq!(store.release(), exchange.upgrade());
    assert_eq!(answer.await.unwrap(), 1, "sequencing stopped once");
    // The release read and the member's standby key were each lost once, as was the assignment.
    assert!(exchange.majority.blips.attempts.load(Ordering::SeqCst) >= 2);
    assert!(exchange.assignments.blips.attempts.load(Ordering::SeqCst) >= 4);
}

#[tokio::test]
async fn a_rotation_read_that_loses_its_quorum_once_still_moves_the_secrets() {
    let exchange = Exchange::start("handover-blip-secrets").await;
    exchange.make_upgrade_current();
    exchange.secrets.replace(crate::secrets::tests::full(3, "a").sign(exchange.domain(), &operator_key())).unwrap();
    lose(&exchange, Loss::OnceEach);
    exchange.fetch(exchange.operator()).await.expect("the secrets moved after the rotation read was made again");
    // The release read and the rotation read, each made twice.
    assert_eq!(exchange.majority.blips.attempts.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn providers_that_answer_and_disagree_refuse_a_take_at_once() {
    let logged = Logged::start("handover-disagree-log");
    let mut exchange = Exchange::start_logged("handover-disagree", Some(logged.engine.clone())).await;
    exchange.schedule_successor(logged.turn, logged.key, logged.boundary);
    exchange.reach(logged.boundary);
    lose(&exchange, Loss::Disagree);
    let start = std::time::Instant::now();
    let err = exchange.take().await.err().expect("keys left while the providers disagree");
    assert!(format!("{err:#}").contains("providers disagree"), "{err:#}");
    assert!(start.elapsed() < Duration::from_millis(200), "no retry waited: {:?}", start.elapsed());
    assert_eq!(attempts(&exchange), 1, "the read was made once");
    assert!(exchange.drains.try_recv().is_err(), "sequencing stopped");
    assert!(!exchange.run.is_finished(), "the predecessor stopped serving");
}

#[tokio::test(start_paused = true)]
async fn a_loss_that_outlasts_the_bound_refuses_within_it() {
    let assignments = Arc::new(crate::handover::assigned::tests::FakeAssignments::default());
    *assignments.blips.loss.lock().unwrap() = Loss::Always;
    let read = crate::handover::assigned::Retrying(assignments.clone());
    let start = tokio::time::Instant::now();
    let err = crate::handover::assigned::Assignments::assigned(&read).await.unwrap_err();
    assert!(format!("{err:#}").contains("quorum lost"), "{err:#}");
    assert!(start.elapsed() <= crate::custody::RETRY_BUDGET, "{:?}", start.elapsed());
    assert!(assignments.reads.load(Ordering::SeqCst) > 3);
}
