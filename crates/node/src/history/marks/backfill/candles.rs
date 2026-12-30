//! This module reads Coinbase's public candles, which need no key. It holds the REST client, its page windows and the
//! parser of its wire rows. The backfill reads these candles for the crypto markets that Coinbase's connection
//! quotes.
//!
//! This module does not decide which stretches to fetch. `gaps` plans them.

use std::time::Duration;

use anyhow::{Context, bail, ensure};
use chrono::{DateTime, SecondsFormat, Utc};
use engine_core::Fixed;
use engine_core::types::Millis;
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderValue, USER_AGENT};
use reqwest::{Client, redirect};
use serde_json::Value;

use crate::history::marks::backfill::Candle;
use crate::history::marks::backfill::vendor::serviced;

/// The most candles that the endpoint returns for one request, 300.
const MAX_CANDLES: Millis = 300;
/// How long one candles request may take, 10 seconds. The time includes setting up the connection and reading the
/// whole body. A page of 300 one-minute candles is about 18 KB. It arrived in about a quarter of a second from a
/// development machine. The timeout allows a slow venue about forty times that. A request that times out fails the
/// market's backfill, which is tried again five minutes later.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// The most bytes that one candles response may carry, 256 KiB. A response of 300 rows of six numbers never comes
/// near this limit.
const MAX_RESPONSE_BYTES: u64 = 256 * 1024;
/// The pause between page requests, 200 milliseconds, which stays under the venue's public rate limit.
pub(super) const PAGE_PACE: Duration = Duration::from_millis(200);
/// The most pages that one resolution's backfill fetches, 1,000, so that a misconfigured depth cannot loop without
/// limit. The default depths need at most a few hundred pages.
pub(super) const MAX_PAGES: usize = 1_000;

/// The public candles client for one venue endpoint.
pub struct Candles {
    http: Client,
    base_url: String,
}

impl Candles {
    /// Builds the bounded client without contacting the venue.
    /// Error cases:
    /// - the HTTP client cannot be built
    pub fn new(base_url: &str) -> anyhow::Result<Self> {
        let roots = webpki_root_certs::TLS_SERVER_ROOT_CERTS
            .iter()
            .map(|cert| reqwest::Certificate::from_der(cert))
            .collect::<Result<Vec<_>, _>>()
            .context("loading candles TLS roots")?;
        let mut headers = HeaderMap::new();
        // The venue rejects a request without a user agent with HTTP 400, and the client sends none by default.
        headers
            .insert(USER_AGENT, HeaderValue::from_static(concat!("monkeytrading-engine/", env!("CARGO_PKG_VERSION"))));
        let http = Client::builder()
            .tls_certs_only(roots)
            .default_headers(headers)
            .no_proxy()
            .redirect(redirect::Policy::none())
            .timeout(REQUEST_TIMEOUT)
            .connect_timeout(REQUEST_TIMEOUT)
            .build()
            .context("building the candles client")?;
        Ok(Self { http, base_url: base_url.trim_end_matches('/').to_owned() })
    }

    /// Returns the candles whose buckets start in [`start`, `end`], newest first, at `granularity` seconds.
    ///
    /// The endpoint answers with at most the `MAX_CANDLES` most recent candles, so wider windows are split into
    /// pages, as `windows` describes. The function calls `between` after every body chunk. When `service` is given,
    /// it also calls `between` at least every `service` during a slow body. The same `service` argument makes it call
    /// `between` at least every `vendor::SERVICE` while it waits for the response's headers. A slow body therefore
    /// cannot stall a caller's own deadline, such as the marks task's live-sample flush, for the body's whole length.
    /// Error cases:
    /// - the request times out or fails
    /// - the status is not success
    /// - the body exceeds the byte limit
    /// - the body is not UTF-8
    /// - a row does not parse
    /// - `between` fails, which fails the fetch with its error
    pub async fn fetch_with(
        &self,
        product: &str,
        granularity: u32,
        start: Millis,
        end: Millis,
        service: Option<Duration>,
        mut between: impl FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<Vec<Candle>> {
        // The product holds only letters, digits, `-`, `_` and `.`, so it carries no `/`, `?` or `#`. A product made
        // only of dots passes, and URL parsing then resolves it.
        ensure!(
            product.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')),
            "the product {product:?} is not one safe path segment"
        );
        let span = format!("{product} {granularity}s {start}..{end}");
        let url = format!(
            "{}/products/{product}/candles?granularity={granularity}&start={}&end={}",
            self.base_url,
            rfc3339(start),
            rfc3339(end),
        );
        let sent = self.http.get(&url).send();
        let response = match service {
            Some(_) => serviced(sent, &mut between).await?,
            None => sent.await,
        }
        .with_context(|| format!("fetching candles for {span}"))?
        .error_for_status()
        .with_context(|| format!("fetching candles for {span}"))?;
        // Read the body incrementally under the byte limit, so a hostile or broken endpoint cannot grow the response
        // without limit. Service the caller on progress and on the interval, so a body that stalls between chunks
        // never delays the caller past `service`.
        let mut body = Vec::new();
        let mut chunks = response.bytes_stream();
        let append = |body: &mut Vec<u8>, chunk: &[u8]| -> anyhow::Result<()> {
            ensure!(
                body.len().saturating_add(chunk.len()) as u64 <= MAX_RESPONSE_BYTES,
                "the candles response for {span} exceeds {MAX_RESPONSE_BYTES} bytes"
            );
            body.extend_from_slice(chunk);
            Ok(())
        };
        match service {
            Some(period) => {
                let mut ticks = tokio::time::interval(period);
                ticks.tick().await;
                loop {
                    tokio::select! {
                        chunk = chunks.next() => {
                            let Some(chunk) = chunk else { break };
                            let chunk = chunk.with_context(|| format!("reading candles for {span}"))?;
                            append(&mut body, &chunk)?;
                            between().with_context(|| format!("servicing while reading candles for {span}"))?;
                        }
                        _ = ticks.tick() => {
                            between().with_context(|| format!("servicing while reading candles for {span}"))?
                        }
                    }
                }
            }
            None => {
                while let Some(chunk) = chunks.next().await {
                    let chunk = chunk.with_context(|| format!("reading candles for {span}"))?;
                    append(&mut body, &chunk)?;
                    between().with_context(|| format!("servicing while reading candles for {span}"))?;
                }
            }
        }
        let text = std::str::from_utf8(&body).with_context(|| format!("the candles for {span} are not UTF-8"))?;
        parse_candles(text).with_context(|| format!("parsing candles for {span}"))
    }
}

/// Returns the request windows, newest first, for the `depth_ms` before `now`, with buckets `granularity_ms` wide.
#[cfg(test)]
pub fn windows(now: Millis, depth_ms: Millis, granularity_ms: Millis) -> Vec<(Millis, Millis)> {
    windows_between(now.saturating_sub(depth_ms), now, granularity_ms)
}

/// Returns the request windows, newest first, for [`oldest`, `newest`], with buckets `granularity_ms` wide.
/// Each window asks for at most the `MAX_CANDLES` buckets ending at its end. The next window ends one bucket before
/// the previous window's oldest bucket.
pub fn windows_between(oldest: Millis, newest: Millis, granularity_ms: Millis) -> Vec<(Millis, Millis)> {
    let step = MAX_CANDLES * granularity_ms;
    let mut windows = Vec::new();
    let mut end = newest;
    // Produce up to one window past the page limit, so that the caller sees a depth over the limit and rejects it,
    // rather than the depth being truncated. A depth near the range of `Millis` cannot loop past the limit or
    // underflow.
    while end >= oldest && windows.len() <= MAX_PAGES {
        let start = (end - (MAX_CANDLES - 1) * granularity_ms).max(oldest);
        windows.push((start, end));
        end = end.saturating_sub(step);
    }
    windows
}

/// Converts the venue's JSON into candles. The JSON holds `[time, low, high, open, close, volume]` rows, newest
/// first, with prices as numbers or strings. The volume column is not read. A malformed row is rejected rather than
/// guessed at.
/// Error cases:
/// - the text is not a JSON array of six-element rows
/// - a time is not an integer
/// - a time is negative
/// - a time overflows milliseconds
/// - a price is neither a number nor a string
/// - a price does not parse
/// - a price is outside the valid input range
pub fn parse_candles(text: &str) -> anyhow::Result<Vec<Candle>> {
    let rows: Vec<Value> = serde_json::from_str(text).context("the candles are not a JSON array")?;
    rows.iter().map(candle).collect()
}

/// Parses one row for `parse_candles`.
/// Error cases:
/// - as for `parse_candles`
fn candle(row: &Value) -> anyhow::Result<Candle> {
    let columns = row.as_array().context("a candle is not an array")?;
    ensure!(columns.len() == 6, "a candle has {} columns, not 6", columns.len());
    let seconds = columns[0].as_i64().context("a candle time is not an integer")?;
    ensure!(seconds >= 0, "a candle time is negative");
    let price = |column: usize| price(&columns[column]);
    Ok(Candle {
        ts: seconds.checked_mul(1_000).context("a candle time overflows milliseconds")?,
        open: price(3)?,
        high: price(2)?,
        low: price(1)?,
        close: price(4)?,
    })
}

/// Reads a price that a provider sends as a JSON number or string. A string is read exactly to the engine's
/// precision. A fractional number is converted through `f64` and rounded to nine decimals, so digits past `f64`'s
/// precision are lost. A string with more than nine decimals does not parse.
/// Error cases:
/// - the value is neither a number nor a string
/// - the value does not parse
/// - the value is outside the valid input range
pub(super) fn price(value: &Value) -> anyhow::Result<Fixed> {
    let owned;
    let text: &str = match value {
        Value::String(text) => text,
        // `Number::to_string` renders small magnitudes in exponent notation, which the fixed-point parser rejects.
        // Nine fractional digits is exactly the parser's precision. The conversion keeps only what the `f64` held.
        Value::Number(number) if number.as_f64().is_some_and(|f| f != f.trunc()) => {
            owned = format!("{:.9}", number.as_f64().expect("checked above"));
            &owned
        }
        Value::Number(number) => {
            owned = number.to_string();
            &owned
        }
        other => bail!("a candle price is a {}", other),
    };
    let price: Fixed = text.parse().with_context(|| format!("a candle price {text:?} does not parse"))?;
    ensure!(price.is_valid_input(), "a candle price {price} is out of range");
    Ok(price)
}

/// Returns `ts` as the RFC 3339 UTC second that the candles endpoint accepts.
fn rfc3339(ts: Millis) -> String {
    DateTime::<Utc>::from_timestamp_millis(ts)
        .expect("millisecond timestamps build")
        .to_rfc3339_opts(SecondsFormat::Secs, true)
}
