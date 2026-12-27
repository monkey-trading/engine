//! A case that waits on the asker for ever fails naming itself at its deadline, not at the job's timeout.

use super::*;

/// How long a case that waits for the asker to give the sequencer a verification gets: about thirty times a
/// loaded run's longest, so a miss is a hang.
const CASE_DEADLINE: Duration = Duration::from_secs(30);

/// Awaits `run` for up to `CASE_DEADLINE`, panicking with the `case` it was in on a miss.
pub(super) async fn within<T>(case: &str, run: impl Future<Output = T>) -> T {
    timeout(CASE_DEADLINE, run)
        .await
        .unwrap_or_else(|_| panic!("{case} did not finish in {CASE_DEADLINE:?}: the asker gave the sequencer nothing"))
}

#[tokio::test(start_paused = true)]
#[should_panic(expected = "a case that waits for ever did not finish")]
async fn a_case_that_waits_for_ever_fails_naming_itself() {
    within("a case that waits for ever", std::future::pending::<()>()).await;
}
