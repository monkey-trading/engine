//! A lost quorum told from a disagreement, and the bounded retry of the first.

use super::*;

use std::sync::atomic::{AtomicUsize, Ordering};

use crate::custody::quorum::Quorum;

fn quorum() -> Quorum<()> {
    Quorum::new(vec![("a".into(), ()), ("b".into(), ()), ("c".into(), ())]).unwrap()
}

fn failed() -> anyhow::Result<u8> {
    anyhow::bail!("provider down")
}

#[test]
fn too_few_answers_is_told_from_answers_that_disagree() {
    let quorum = quorum();
    let few = quorum.vote("op", vec![Ok(1u8), failed(), failed()]).unwrap_err();
    assert!(too_few_answered(&few) && format!("{few:#}").contains("quorum lost for op"), "{few:#}");
    let none = quorum.vote("op", vec![failed(), failed(), failed()]).unwrap_err();
    assert!(too_few_answered(&none), "{none:#}");
    let split = quorum.vote("op", vec![Ok(1u8), Ok(2), failed()]).unwrap_err();
    assert!(!too_few_answered(&split) && format!("{split:#}").contains("quorum lost for op"), "{split:#}");
    let three = quorum.vote("op", vec![Ok(1u8), Ok(2), Ok(3)]).unwrap_err();
    assert!(!too_few_answered(&three), "{three:#}");
    assert_eq!(quorum.vote("op", vec![Ok(1u8), Ok(1), failed()]).unwrap().0, 1);
}

#[tokio::test(start_paused = true)]
async fn a_read_that_passes_first_time_waits_for_nothing() {
    let start = Instant::now();
    assert_eq!(until_answered(|| async { Ok(7) }).await.unwrap(), 7);
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn a_read_short_of_answers_is_made_again_until_they_come() {
    let calls = AtomicUsize::new(0);
    let read = || async {
        match calls.fetch_add(1, Ordering::SeqCst) {
            0..=2 => Err(anyhow::Error::new(TooFewAnswers).context("quorum lost")),
            _ => Ok(1),
        }
    };
    assert_eq!(until_answered(read).await.unwrap(), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 4);
}

#[tokio::test(start_paused = true)]
async fn a_disagreement_or_other_failure_is_not_made_again() {
    let calls = AtomicUsize::new(0);
    let read = || async {
        calls.fetch_add(1, Ordering::SeqCst);
        anyhow::bail!("providers disagree") as anyhow::Result<()>
    };
    until_answered(read).await.unwrap_err();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn a_loss_that_outlasts_the_budget_fails_within_it() {
    let calls = AtomicUsize::new(0);
    let start = Instant::now();
    let read = || async {
        calls.fetch_add(1, Ordering::SeqCst);
        Err(anyhow::Error::new(TooFewAnswers).context("quorum lost")) as anyhow::Result<()>
    };
    let error = until_answered(read).await.unwrap_err();
    assert!(too_few_answered(&error));
    assert!(start.elapsed() <= BUDGET, "{:?}", start.elapsed());
    assert!(calls.load(Ordering::SeqCst) > 3);
}
