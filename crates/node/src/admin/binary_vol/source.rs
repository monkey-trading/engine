//! The volatility source: the 30-day volatility index of a crypto options venue, read over HTTPS by the operator's
//! worker, a separate service outside the enclave, one request per underlying.

use std::time::Duration;

use anyhow::{Context, bail, ensure};
use engine_core::types::Millis;
use reqwest::{Client, Url};
use serde::Deserialize;

use crate::config::BinaryVolSection;

/// Bounds the downloaded answer; the host controls the network.
const MAX_BYTES: usize = 1024 * 1024;
/// The window of one-minute buckets each read asks for.
const WINDOW_MS: Millis = 15 * 60_000;
/// How far past the worker's clock a bucket may be stamped.
const FUTURE_SKEW_MS: Millis = 60_000;

#[derive(Deserialize)]
struct Answer {
    result: Data,
}

#[derive(Deserialize)]
struct Data {
    /// Rows of `[time ms, open, high, low, close]`, in volatility points.
    data: Vec<[f64; 5]>,
}

/// `currency`'s newest volatility reading at `now`, in bps of one (45 points is 4500), and its time.
/// Error cases:
/// - the request fails, times out, exceeds the byte bound or answers with a status but 200
/// - the answer does not parse, holds no bucket, or its newest is older than the section's `max_age` or stamped
///   ahead of `now`
/// - the close is not a positive finite number below 1000 points
pub(super) async fn read(
    section: &BinaryVolSection,
    client: &Client,
    currency: &str,
    now: Millis,
) -> anyhow::Result<(i64, Millis)> {
    let mut url = Url::parse(&section.source)?;
    url.query_pairs_mut()
        .append_pair("currency", currency)
        .append_pair("resolution", "60")
        .append_pair("start_timestamp", &(now - WINDOW_MS).to_string())
        .append_pair("end_timestamp", &now.to_string());
    let exchange = async {
        let mut response = client.get(url).send().await?.error_for_status()?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(bytes.len().saturating_add(chunk.len()) <= MAX_BYTES, "the source's answer exceeds its byte bound");
            bytes.extend_from_slice(&chunk);
        }
        anyhow::Ok(bytes)
    };
    let bytes = tokio::time::timeout(section.timeout, exchange).await.context("the source's request timed out")??;
    parse(&bytes, now, section.max_age)
}

/// The newest bucket's close in `bytes`, read at `now`.
/// Error cases:
/// - see `read`
fn parse(bytes: &[u8], now: Millis, max_age: Duration) -> anyhow::Result<(i64, Millis)> {
    let answer: Answer = serde_json::from_slice(bytes).context("the source's answer does not parse")?;
    let newest = answer
        .result
        .data
        .iter()
        .max_by(|a, b| a[0].total_cmp(&b[0]))
        .context("the source answered with no volatility bucket")?;
    let (at, close) = (newest[0], newest[4]);
    ensure!(at.is_finite() && (0.0..1e15).contains(&at), "the source's bucket time is out of range");
    let at = at as Millis;
    let age_limit = Millis::try_from(max_age.as_millis()).unwrap_or(Millis::MAX);
    ensure!(at <= now + FUTURE_SKEW_MS, "the source's newest bucket is stamped ahead of the worker's clock");
    if now - at > age_limit {
        bail!("the source's newest bucket is {} ms old, past {age_limit} ms", now - at);
    }
    ensure!(close.is_finite() && close > 0.0 && close < 1000.0, "the source's volatility {close} is out of range");
    Ok(((close * 100.0).round() as i64, at))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX_AGE: Duration = Duration::from_secs(600);

    fn answer(rows: &str) -> Vec<u8> {
        format!(r#"{{"jsonrpc":"2.0","result":{{"data":[{rows}]}}}}"#).into_bytes()
    }

    #[test]
    fn the_newest_bucket_closes_in_bps_of_one() {
        let bytes = answer("[1000000,44,46,43,44.5],[1060000,45,46,44,45.234],[1120000,45,46,44,45.676]");
        assert_eq!(parse(&bytes, 1_130_000, MAX_AGE).unwrap(), (4568, 1_120_000));
        let unordered = answer("[1120000,45,46,44,45.0],[1060000,45,46,44,50.0]");
        assert_eq!(parse(&unordered, 1_130_000, MAX_AGE).unwrap(), (4500, 1_120_000));
    }

    #[test]
    fn an_old_future_empty_or_implausible_reading_is_refused() {
        let at = |rows: &str, now| parse(&answer(rows), now, MAX_AGE);
        assert!(at("", 1_000_000).is_err(), "no bucket");
        assert!(at("[1000000,1,1,1,45]", 1_000_000 + 601_000).is_err(), "older than max_age");
        assert!(at("[1000000,1,1,1,45]", 1_000_000 + 600_000).is_ok());
        assert!(at("[2000000,1,1,1,45]", 1_000_000).is_err(), "stamped ahead of the clock");
        assert!(at("[1000000,1,1,1,0]", 1_000_000).is_err());
        assert!(at("[1000000,1,1,1,-4]", 1_000_000).is_err());
        assert!(at("[1000000,1,1,1,5000]", 1_000_000).is_err());
        assert!(parse(b"not json", 1, MAX_AGE).is_err());
        assert!(parse(br#"{"result":{"data":[[1,2,3]]}}"#, 1, MAX_AGE).is_err());
    }
}
