//! This module holds the vendors' REST clients. Massive's aggregates and Alpaca's bars share one bounded, paced and
//! authenticated GET. Both vendors need the same request handling, so one client type, `Vendor`, implements it. Each
//! vendor gets its own instance, with its own key and its own pace.
//!
//! Each client holds the key that its feed connection uses, and sends the key in a header, never in a URL. A client
//! follows a vendor's `next_url` only on the vendor's own origin.
//!
//! This module does not parse the vendors' bars. `massive` and `alpaca` parse them.

use std::time::Duration;

use anyhow::{Context, bail, ensure};
use futures_util::StreamExt;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderName, HeaderValue, USER_AGENT};
use reqwest::{Client, Url, redirect};
use serde_json::Value;
use tokio::time::Instant;

use crate::config::{ApiKey, BackfillSection, VendorBackfill, Venue};
use crate::history::marks::backfill::Candles;

/// How long one request may take, 30 seconds, or 1 second in tests. The time includes setting up the connection and
/// reading the whole body. A page holds up to 50,000 bars from Massive or 10,000 from Alpaca. A bar of eight numbers
/// is roughly 100 bytes, so a full page from Massive is an estimated 5 MB. The wait is three times the candles
/// request's. No measurement sets this value, since no vendor page has been timed. A shorter wait could fail a large
/// page that is slow but still arriving. A longer wait would hold the backfill, which fetches one market at a time,
/// on a stalled request for longer. A request that times out fails the market's backfill, which is tried again five
/// minutes later.
const REQUEST_TIMEOUT: Duration = if cfg!(test) { Duration::from_secs(1) } else { Duration::from_secs(30) };
/// The most bytes that one page may carry, 16 MiB, or 1 MiB in tests. A page of 50,000 bars of eight numbers stays
/// well under the 16 MiB limit. The test limit is smaller than such a page.
const MAX_RESPONSE_BYTES: u64 = if cfg!(test) { 1 << 20 } else { 16 << 20 };
/// The most pages that one request window may follow, 1,000.
pub(super) const MAX_PAGES: usize = 1_000;
/// How often a request in flight lets the caller service the live-sample queue. The interval is one second, or 25
/// milliseconds in tests. A pacing wait services the queue at least every `SERVICE_SLICE`.
const SERVICE: Duration = if cfg!(test) { Duration::from_millis(25) } else { Duration::from_secs(1) };
/// The longest that a pacing wait sleeps before it services the queue, 250 milliseconds.
const SERVICE_SLICE: Duration = Duration::from_millis(250);

/// The vendor keys that the feed connections hold, by venue. The first connection of a venue that has a key supplies
/// it. A vendor with no key here backfills nothing.
#[derive(Clone, Debug, Default)]
pub struct Keys {
    pub massive: Option<ApiKey>,
    /// The key ID and the secret key.
    pub alpaca: Option<(ApiKey, ApiKey)>,
}

/// Every provider that the config enables, each with the client that its markets read through.
pub struct Providers {
    pub(super) coinbase: Candles,
    pub(super) massive: Option<Vendor>,
    pub(super) alpaca: Option<Vendor>,
}

impl Providers {
    /// Builds the clients that `cfg` asks for, without contacting any provider. A vendor section with no key in
    /// `keys` gets no client, and `sources` maps none of its markets to it.
    /// Error cases:
    /// - the Coinbase client cannot be built
    /// - a vendor client cannot be built
    pub fn new(cfg: &BackfillSection, keys: Keys) -> anyhow::Result<Self> {
        let build = |venue: Venue, section: Option<&VendorBackfill>, auth: Option<Vec<(HeaderName, ApiKey)>>| match (
            section, auth,
        ) {
            (Some(section), Some(auth)) => Vendor::new(venue, section, auth).map(Some),
            (Some(_), None) => {
                tracing::warn!(venue = venue.name(), "no key for the provider backfill: its markets stay log-derived");
                Ok(None)
            }
            (None, _) => Ok(None),
        };
        let massive = keys.massive.map(|key| vec![(AUTHORIZATION, key)]);
        let alpaca = keys.alpaca.map(|(id, secret)| {
            vec![
                (HeaderName::from_static("apca-api-key-id"), id),
                (HeaderName::from_static("apca-api-secret-key"), secret),
            ]
        });
        Ok(Self {
            coinbase: Candles::new(&cfg.base_url)?,
            massive: build(Venue::Massive, cfg.massive.as_ref(), massive)?,
            alpaca: build(Venue::Alpaca, cfg.alpaca.as_ref(), alpaca)?,
        })
    }
}

/// One vendor's REST client.
pub(super) struct Vendor {
    http: Client,
    origin: Url,
    pub(super) base: String,
    /// The least time between the starts of two requests, derived from the plan's requests per minute.
    pace: Duration,
    last: tokio::sync::Mutex<Option<Instant>>,
}

impl Vendor {
    /// Builds the client for `venue`'s `section`, sending `auth` on every request.
    /// Error cases:
    /// - a key is not a valid header value
    /// - the section's base URL does not parse
    /// - the TLS roots do not load
    /// - the client cannot be built
    fn new(venue: Venue, section: &VendorBackfill, auth: Vec<(HeaderName, ApiKey)>) -> anyhow::Result<Self> {
        let roots = webpki_root_certs::TLS_SERVER_ROOT_CERTS
            .iter()
            .map(|cert| reqwest::Certificate::from_der(cert))
            .collect::<Result<Vec<_>, _>>()
            .context("loading the vendor TLS roots")?;
        let mut headers = HeaderMap::new();
        headers
            .insert(USER_AGENT, HeaderValue::from_static(concat!("monkeytrading-engine/", env!("CARGO_PKG_VERSION"))));
        for (name, key) in auth {
            // Massive accepts its key as a bearer token, and Alpaca's headers carry the key bare.
            let text = if name == AUTHORIZATION { format!("Bearer {}", key.expose()) } else { key.expose().to_owned() };
            let mut value = HeaderValue::from_str(&text)
                .map_err(|_| anyhow::anyhow!("the {} key is not a valid header value", venue.name()))?;
            value.set_sensitive(true);
            headers.insert(name, value);
        }
        let http = Client::builder()
            .tls_certs_only(roots)
            .default_headers(headers)
            .no_proxy()
            .redirect(redirect::Policy::none())
            .timeout(REQUEST_TIMEOUT)
            .connect_timeout(REQUEST_TIMEOUT)
            .build()
            .with_context(|| format!("building the {} client", venue.name()))?;
        let base = section.base_url.trim_end_matches('/').to_owned();
        Ok(Self {
            http,
            origin: Url::parse(&base).with_context(|| format!("{} base_url", venue.name()))?,
            base,
            pace: Duration::from_secs(60) / section.requests_per_minute.max(1),
            last: tokio::sync::Mutex::new(None),
        })
    }

    /// Waits out the pace since the last request, calling `between` as it goes.
    /// Error cases:
    /// - `between` fails
    async fn paced(&self, between: &mut impl FnMut() -> anyhow::Result<()>) -> anyhow::Result<()> {
        let mut last = self.last.lock().await;
        if let Some(at) = *last {
            while let Some(left) = (at + self.pace).checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) {
                tokio::time::sleep(left.min(SERVICE_SLICE)).await;
                between()?;
            }
        }
        *last = Some(Instant::now());
        Ok(())
    }

    /// Returns whether `url` is on the vendor's own origin, so that a `next_url` never sends the key elsewhere.
    pub(super) fn own(&self, url: &Url) -> bool {
        url.scheme() == self.origin.scheme()
            && url.host_str() == self.origin.host_str()
            && url.port_or_known_default() == self.origin.port_or_known_default()
    }

    /// Makes one paced GET of `url`, and reads its JSON body under the byte limit.
    /// Error cases:
    /// - `url` is not on the vendor's origin
    /// - the request fails or times out
    /// - the status is not success; a 429 means that the plan's limit was passed
    /// - the body exceeds the limit
    /// - the body is not JSON
    /// - `between` fails
    pub(super) async fn get(
        &self,
        url: &Url,
        span: &str,
        mut between: impl FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<Value> {
        ensure!(self.own(url), "the request for {span} is not on the vendor's origin");
        self.paced(&mut between).await?;
        let fetched = async {
            let response = self.http.get(url.clone()).send().await.with_context(|| format!("fetching {span}"))?;
            let status = response.status();
            if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                let wait = response.headers().get("retry-after").and_then(|v| v.to_str().ok()).unwrap_or("unstated");
                bail!("fetching {span}: the plan's rate limit was passed (retry-after {wait})");
            }
            ensure!(status.is_success(), "fetching {span}: HTTP {status}");
            read_body(response, span).await
        };
        let body = serviced(fetched, &mut between).await??;
        serde_json::from_slice(&body).with_context(|| format!("parsing {span}"))
    }
}

/// Awaits `work`, and calls `between` every `SERVICE` meanwhile. The marks task therefore drains its live queue while
/// a provider is slow to answer or to finish a body.
/// Error cases:
/// - `between` fails
pub(super) async fn serviced<T>(
    work: impl Future<Output = T>,
    between: &mut impl FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<T> {
    tokio::pin!(work);
    let mut ticks = tokio::time::interval(SERVICE);
    ticks.tick().await;
    loop {
        tokio::select! {
            out = &mut work => return Ok(out),
            _ = ticks.tick() => between()?,
        }
    }
}

/// Reads `response`'s body under `MAX_RESPONSE_BYTES`.
/// Error cases:
/// - the body exceeds the limit
/// - a read fails
async fn read_body(response: reqwest::Response, span: &str) -> anyhow::Result<Vec<u8>> {
    let (mut body, mut chunks) = (Vec::new(), response.bytes_stream());
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.with_context(|| format!("reading {span}"))?;
        ensure!(
            (body.len() + chunk.len()) as u64 <= MAX_RESPONSE_BYTES,
            "the response for {span} exceeds {MAX_RESPONSE_BYTES} bytes"
        );
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Returns `text` as one path segment, after checking that it holds only letters, digits, `-`, `_`, `.` and `:`, and a
/// character other than a dot. URL parsing resolves `.` and `..` as steps through the path, and an empty segment
/// doubles a slash.
/// Error cases:
/// - `text` is empty or holds only dots
/// - `text` holds a character outside letters, digits, `-`, `_`, `.` and `:`
pub(super) fn segment(text: &str) -> anyhow::Result<&str> {
    ensure!(
        text.chars().any(|c| c != '.')
            && text.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':')),
        "the symbol {text:?} is not one safe path segment"
    );
    Ok(text)
}

/// Returns the pagination cursor `name` of a vendor's `page`. Returns `None` when the cursor is absent or null, which
/// marks the last page.
/// Error cases:
/// - the cursor is neither absent, null nor text, so the last page cannot be told from a malformed page
pub(super) fn cursor<'a>(page: &'a Value, name: &str) -> anyhow::Result<Option<&'a str>> {
    match page.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(other) => bail!("the page's {name} is {other}, not text, so the series cannot be paged"),
    }
}
