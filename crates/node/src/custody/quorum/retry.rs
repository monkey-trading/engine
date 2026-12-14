//! Telling a quorum lost for want of answers from one whose answers disagree. A read that finds too few
//! providers answering may find them again a moment on, so the handover's reads, which a take makes in a
//! row and each must pass, ride it out within a bound (`until_answered`); a read whose providers answer
//! and differ fails at once.

use std::fmt;
use std::future::Future;
use std::time::Duration;

use tokio::time::{Instant, sleep};
use tracing::debug;

/// The longest one read waits for its providers to answer again. A take makes under ten such reads, far
/// inside the successor's `REPLY_TIMEOUT`.
pub(crate) const BUDGET: Duration = Duration::from_secs(15);

/// The wait before the first retry, doubling after each.
const FIRST_WAIT: Duration = Duration::from_millis(250);

/// The cause of a lost quorum when fewer providers answered than a majority needs, as opposed to enough
/// answering with no majority agreeing.
#[derive(Debug)]
pub(crate) struct TooFewAnswers;

impl fmt::Display for TooFewAnswers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("too few providers answered")
    }
}

impl std::error::Error for TooFewAnswers {}

/// Whether `error` is a quorum lost for want of answers (`TooFewAnswers`).
pub(crate) fn too_few_answered(error: &anyhow::Error) -> bool {
    error.downcast_ref::<TooFewAnswers>().is_some()
}

/// `read`, again after a wait while it fails for want of answers, until `BUDGET` has passed; any other
/// failure, and the first success, return at once.
/// Error cases:
/// - `read` fails otherwise, or keeps finding too few providers answering through the budget
pub(crate) async fn until_answered<T, F, Fut>(mut read: F) -> anyhow::Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = anyhow::Result<T>>,
{
    let start = Instant::now();
    let mut wait = FIRST_WAIT;
    loop {
        match read().await {
            Err(error) if too_few_answered(&error) && start.elapsed() + wait <= BUDGET => {
                debug!("too few custody providers answered, reading again in {wait:?}: {error:#}");
                sleep(wait).await;
                wait *= 2;
            }
            other => return other,
        }
    }
}

#[cfg(test)]
mod tests;
