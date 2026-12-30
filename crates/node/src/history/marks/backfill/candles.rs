//! Coinbase's public candles: the REST client, its page windows and its wire rows, which need no key.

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

/// The most candles the endpoint returns for one request.
const MAX_CANDLES: Millis = 300;
/// How long one candles request may take, 10 seconds. The time includes setting up the connection and reading the
/// whole body. A page of 300 one-minute candles is about 18 KB. It arrived in about a quarter of a second from a
/// development machine. The timeout allows a slow venue about forty times that. A request that times out fails the
/// market's backfill, which is tried again five minutes later.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// The most bytes one candles response may carry: 300 rows of six numbers never approach it.
const MAX_RESPONSE_BYTES: u64 = 256 * 1024;
/// The pace between page requests, under the venue's public rate limit.
pub(super) const PAGE_PACE: Duration = Duration::from_millis(200);
/// The most pages one resolution's backfill fetches, so a misconfigured depth cannot loop
/// unbounded; the default depths need at most a few hundred.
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
        // The venue refuses a request without one (HTTP 400), and the client sends none by default.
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

    /// The candles whose buckets start in [`start`, `end`], newest first, at `granularity`
    /// seconds. The endpoint answers at most the `MAX_CANDLES` most recent; wider windows page
    /// (see `windows`). Calls `between` after every body chunk, and at least every `service` while
    /// the body trickles when one is given: one slow request cannot stall a caller's own deadline
    /// (the marks task's live-sample flush) for the request's whole length.
    /// Error cases:
    /// - the request times out or fails, the status is not success, the body exceeds the byte
    ///   bound, or a row does not parse; `between` failing fails the fetch with its error
    pub async fn fetch_with(
        &self,
        product: &str,
        granularity: u32,
        start: Millis,
        end: Millis,
        service: Option<Duration>,
        mut between: impl FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<Vec<Candle>> {
        // A symbol never carries path or query characters: it is one path segment of the request.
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
        // Read incrementally under the byte bound, so a hostile or broken endpoint cannot grow
        // the response without limit, and service the caller on progress and on the interval: a
        // body that stalls between chunks never delays it past `service`.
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

/// The request windows, newest first, that cover the `depth_ms` before `now` at `granularity_ms` a bucket width.
#[cfg(test)]
pub fn windows(now: Millis, depth_ms: Millis, granularity_ms: Millis) -> Vec<(Millis, Millis)> {
    windows_between(now.saturating_sub(depth_ms), now, granularity_ms)
}

/// The request windows, newest first, that cover [`oldest`, `newest`] at `granularity_ms` a bucket width: each asks for
/// the `MAX_CANDLES` buckets ending at its end, and the next ends one bucket before the previous one's oldest.
pub fn windows_between(oldest: Millis, newest: Millis, granularity_ms: Millis) -> Vec<(Millis, Millis)> {
    let step = MAX_CANDLES * granularity_ms;
    let mut windows = Vec::new();
    let mut end = newest;
    // One past the page bound, so a depth over it is visible to the caller's refusal rather than
    // truncated; a depth near Millis' range cannot loop past it or underflow.
    while end >= oldest && windows.len() <= MAX_PAGES {
        let start = (end - (MAX_CANDLES - 1) * granularity_ms).max(oldest);
        windows.push((start, end));
        end = end.saturating_sub(step);
    }
    windows
}

/// Turns the venue's JSON — `[time, low, high, open, close, volume]` rows, newest first, prices
/// as numbers or strings — into candles. A malformed row is refused rather than guessed at.
/// Error cases:
/// - the text is not a JSON array of six-element rows, an element is neither a number nor a
///   string, a price does not parse or is outside the valid input range, or a time is negative
pub fn parse_candles(text: &str) -> anyhow::Result<Vec<Candle>> {
    let rows: Vec<Value> = serde_json::from_str(text).context("the candles are not a JSON array")?;
    rows.iter().map(candle).collect()
}

/// One parsed row of `parse_candles`.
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

/// A price a provider sends as a JSON number or string, read exactly to the engine's precision.
/// Error cases:
/// - it is neither, does not parse, or is outside the valid input range
pub(super) fn price(value: &Value) -> anyhow::Result<Fixed> {
    let owned;
    let text: &str = match value {
        Value::String(text) => text,
        // `Number::to_string` renders small magnitudes in exponent notation, which the fixed
        // parser rejects; nine fractional digits is exactly its precision, so a plain decimal
        // conversion loses nothing it could keep.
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

/// `ts` as the RFC 3339 UTC second the candles endpoint takes.
fn rfc3339(ts: Millis) -> String {
    DateTime::<Utc>::from_timestamp_millis(ts)
        .expect("millisecond timestamps build")
        .to_rfc3339_opts(SecondsFormat::Secs, true)
}
