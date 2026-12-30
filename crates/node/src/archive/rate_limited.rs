//! This module sends a request to the archive again when the server answers `429 Too Many Requests`. A trading server
//! limits the requests from each client address, and the bucket's public origin may limit them too. One rejection
//! therefore does not fail a read of the archive. The request waits as long as the answer asks, and is sent again,
//! up to a limit.

use std::future::Future;
use std::time::Duration;

use reqwest::header::{HeaderValue, RETRY_AFTER};
use reqwest::{Response, StatusCode};
use tracing::info;

/// The most times a request is sent: five. A request that is rejected five times fails. The limit keeps a server
/// that rejects every request from holding a read for more than four waits.
pub(crate) const RATE_LIMITED_SENDS: u32 = 5;

/// The longest wait between two sends: 30 seconds. A longer `Retry-After` is cut to 30 seconds, so the four waits
/// take 2 minutes at most.
const MAX_WAIT: Duration = Duration::from_secs(30);

/// The first wait when an answer gives no number of seconds: 1 second. The wait doubles after each later `429`, so
/// the four waits take 15 seconds.
const BACKOFF: Duration = Duration::from_secs(1);

/// Returns the first answer to a request to `url` that is not `429`. `send` sends the request once. After a `429`,
/// the request waits as long as `wait` returns, and `send` sends it again. It is sent at most `RATE_LIMITED_SENDS`
/// times.
/// Error cases:
/// - `send` fails, with its error
/// - every send is answered `429`
pub(crate) async fn retry_rate_limited<F, Fut>(url: &str, mut send: F) -> anyhow::Result<Response>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = anyhow::Result<Response>>,
{
    let mut sent = 0;
    loop {
        let response = send().await?;
        sent += 1;
        if response.status() != StatusCode::TOO_MANY_REQUESTS {
            return Ok(response);
        }
        anyhow::ensure!(
            sent < RATE_LIMITED_SENDS,
            "{url} answered 429 Too Many Requests to each of {RATE_LIMITED_SENDS} sends"
        );
        let delay = wait(response.headers().get(RETRY_AFTER), sent);
        // The rejected answer goes before the wait, so its connection is not held through it.
        drop(response);
        info!(
            url,
            sent,
            ?delay,
            "the archive answered 429 Too Many Requests, so the request is sent again after a wait"
        );
        tokio::time::sleep(delay).await;
    }
}

/// Returns the wait after the `rejected`th `429` in a row. That is the number of seconds that `retry_after` gives.
/// When it gives none, the wait is `BACKOFF`, doubled for each earlier `429`. The wait is at most `MAX_WAIT`. A
/// `Retry-After` given as an HTTP date counts as giving no number of seconds.
fn wait(retry_after: Option<&HeaderValue>, rejected: u32) -> Duration {
    let named = retry_after.and_then(|value| value.to_str().ok()).and_then(|value| value.trim().parse().ok());
    let doubled = || BACKOFF.saturating_mul(1 << rejected.saturating_sub(1).min(16));
    named.map_or_else(doubled, Duration::from_secs).min(MAX_WAIT)
}

#[cfg(test)]
mod tests;
