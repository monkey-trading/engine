//! The reference prices a quote is judged against: the range of its venue's published trades, or a vendor's quote
//! mids, within the rule's window around the quote's time, and failing those the venue's one-minute candles or bars
//! that overlap the window. A vendor that quoted the window only crossed gives no reference: its bars are not read in
//! place of quotes it showed crossed throughout. Each venue is read over its REST API at the origin `[vote.sources]` names, paced under its
//! public limits, each series's pages bounded, and its keys sent in headers, never in a URL.

use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use engine_core::Fixed;
use engine_core::types::{MarketId, Millis};
use futures_util::StreamExt;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderName, HeaderValue, USER_AGENT};
use reqwest::{Client, Url, redirect};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::Instant;

use crate::config::{ApiKey, Venue, VenueConnection, VenuesSection};
use crate::vote::config::{SourcesSection, read_key};

mod crypto;
mod vendors;

/// How long one request waits.
const REQUEST_TIMEOUT: Duration = if cfg!(test) { Duration::from_secs(2) } else { Duration::from_secs(30) };
/// The most bytes one response may carry: a vendor's page of 50,000 quotes stays well under it.
const MAX_RESPONSE_BYTES: u64 = 16 << 20;
/// The most pages one series follows.
const MAX_PAGES: usize = 20;
/// One minute, a candle's or bar's width.
pub(crate) const MINUTE_MS: Millis = 60_000;

/// What a venue's product is, which decides the endpoints that serve its history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Feed {
    Crypto,
    Forex,
    Futures,
    Stocks,
}

/// A quote source's product for one market: the venue, its own name for the instrument and its kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Product {
    pub venue: Venue,
    pub symbol: String,
    pub feed: Feed,
}

/// What a reference range was read from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Trades,
    Candles,
    Quotes,
    Bars,
}

/// A reference range: the least and greatest price, and how many trades, quotes, candles or bars it holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reference {
    pub kind: Kind,
    pub lo: Fixed,
    pub hi: Fixed,
    pub points: usize,
}

/// The window, in milliseconds, both ends included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Window {
    pub from: Millis,
    pub to: Millis,
}

/// A range being gathered.
#[derive(Debug, Default)]
struct Range {
    bounds: Option<(Fixed, Fixed)>,
    points: usize,
}

/// What a quote's `bid` and `ask` give, as the node's feeds take them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Quoted {
    /// Both sides, uncrossed: their mid.
    Mid(Fixed),
    /// A side empty, as a zero price shows.
    OneSided,
    /// The bid above the ask.
    Crossed,
}

/// A window's quote mids being gathered, with how many quotes it held and how many of them were crossed.
#[derive(Debug, Default)]
struct Mids {
    range: Range,
    held: usize,
    crossed: usize,
}

/// What a window's quotes give.
#[derive(Debug, PartialEq)]
enum FromQuotes {
    /// The range of their mids.
    Range(Reference),
    /// No mid, but not every quote crossed: the bars are read instead.
    Bars,
    /// Every quote crossed: no reference.
    Crossed,
}

/// The venues the voter reads, each with its client.
pub(crate) struct Sources {
    coinbase: Option<Http>,
    kraken: Option<Http>,
    massive: Option<Http>,
    alpaca: Option<Http>,
}

/// One venue's REST client: its origin, the headers its keys go in, and the pace its requests keep.
pub(crate) struct Http {
    client: Client,
    origin: Url,
    base: String,
    pace: Duration,
    last: Mutex<Option<Instant>>,
}

impl Window {
    /// Whether `ms` lies in the window.
    fn holds(self, ms: Millis) -> bool {
        (self.from..=self.to).contains(&ms)
    }

    /// Whether the minute from `start` overlaps the window.
    fn overlaps_minute(self, start: Millis) -> bool {
        start <= self.to && start.saturating_add(MINUTE_MS) > self.from
    }
}

impl Range {
    /// Takes a trade or quote at `price`, or a candle from `low` to `high`.
    fn take(&mut self, low: Fixed, high: Fixed) {
        self.bounds = Some(match self.bounds {
            Some((lo, hi)) => (lo.min(low), hi.max(high)),
            None => (low, high),
        });
        self.points += 1;
    }

    /// The reference of `kind` the range holds; none when it holds nothing.
    fn reference(self, kind: Kind) -> Option<Reference> {
        let (lo, hi) = self.bounds?;
        Some(Reference { kind, lo, hi, points: self.points })
    }
}

impl Mids {
    /// Takes one quote in the window.
    fn take(&mut self, quote: Quoted) {
        self.held += 1;
        match quote {
            Quoted::Mid(mid) => self.range.take(mid, mid),
            Quoted::OneSided => {}
            Quoted::Crossed => self.crossed += 1,
        }
    }

    /// What the quotes taken give: a crossed quote among others that give a mid counts for nothing, but a window
    /// quoted only crossed gives no reference.
    fn given(self) -> FromQuotes {
        let (held, crossed) = (self.held, self.crossed);
        match self.range.reference(Kind::Quotes) {
            Some(quotes) => FromQuotes::Range(quotes),
            None if held > 0 && crossed == held => FromQuotes::Crossed,
            None => FromQuotes::Bars,
        }
    }
}

impl Sources {
    /// Builds each configured venue's client, reading its key files, without contacting any venue.
    /// Error cases:
    /// - a key file cannot be read or holds no valid header value, or a client cannot be built
    pub(crate) fn open(cfg: &SourcesSection) -> anyhow::Result<Self> {
        Self::open_at(cfg, |production| if cfg!(test) { Duration::ZERO } else { production })
    }

    /// Runs `open`, with each venue's requests held to its production pace, for a test that reads at that pace.
    /// Error cases:
    /// - The same cases as `open`'s.
    #[cfg(test)]
    pub(crate) fn open_paced(cfg: &SourcesSection) -> anyhow::Result<Self> {
        Self::open_at(cfg, |production| production)
    }

    /// Runs `open`, with each venue's requests held to the pace that `pace` gives for its production pace.
    /// Error cases:
    /// - The same cases as `open`'s.
    fn open_at(cfg: &SourcesSection, pace: impl Fn(Duration) -> Duration) -> anyhow::Result<Self> {
        let coinbase = cfg.coinbase.as_ref().map(|s| Http::open(&s.base_url, Vec::new(), pace(crypto::COINBASE_PACE)));
        let kraken = cfg.kraken.as_ref().map(|s| Http::open(&s.base_url, Vec::new(), pace(crypto::KRAKEN_PACE)));
        let massive = cfg.massive.as_ref().map(|s| {
            let key = read_key(&s.api_key_file).context("vote.sources.massive.api_key_file")?;
            Http::open(&s.base_url, vec![(AUTHORIZATION, key)], pace(vendors::MASSIVE_PACE))
        });
        let alpaca = cfg.alpaca.as_ref().map(|s| {
            let id = read_key(&s.key_id_file).context("vote.sources.alpaca.key_id_file")?;
            let secret = read_key(&s.secret_key_file).context("vote.sources.alpaca.secret_key_file")?;
            let headers = vec![
                (HeaderName::from_static("apca-api-key-id"), id),
                (HeaderName::from_static("apca-api-secret-key"), secret),
            ];
            Http::open(&s.base_url, headers, pace(vendors::ALPACA_PACE))
        });
        Ok(Self {
            coinbase: coinbase.transpose()?,
            kraken: kraken.transpose()?,
            massive: massive.transpose()?,
            alpaca: alpaca.transpose()?,
        })
    }

    /// Whether the voter reads `venue`'s history.
    pub(crate) fn reads(&self, venue: Venue) -> bool {
        self.client(venue).is_some()
    }

    /// Whether `source`, a quote's source as the log names it, is a venue voters read, as a connection of that venue
    /// names its quotes (`Venue::name`).
    pub(crate) fn names_read_venue(source: &str) -> bool {
        let venues = [
            Venue::Alpaca,
            Venue::Bitstamp,
            Venue::Cme,
            Venue::Coinbase,
            Venue::CoinbaseExchange,
            Venue::Kraken,
            Venue::Massive,
            Venue::Tradermade,
        ];
        venues.into_iter().any(|venue| venue.name() == source && Self::section(venue).is_some())
    }

    /// The `[vote.sources]` section that reads `venue`'s history; none for a venue no voter reads.
    pub(crate) fn section(venue: Venue) -> Option<&'static str> {
        match venue {
            Venue::Coinbase | Venue::CoinbaseExchange => Some("coinbase"),
            Venue::Kraken => Some("kraken"),
            Venue::Massive => Some("massive"),
            Venue::Alpaca => Some("alpaca"),
            Venue::Bitstamp | Venue::Cme | Venue::Tradermade => None,
        }
    }

    /// The reference range of `product` within `window`: the venue's trades or quote mids, else its candles or bars;
    /// none when it published neither there.
    /// Error cases:
    /// - the voter does not read the venue, a request fails, or an answer does not parse
    pub(crate) async fn reference(&self, product: &Product, window: Window) -> anyhow::Result<Option<Reference>> {
        let http = self.client(product.venue).with_context(|| format!("the voter reads no {:?}", product.venue))?;
        let symbol = product.symbol.as_str();
        match product.venue {
            Venue::Coinbase | Venue::CoinbaseExchange => crypto::coinbase(http, symbol, window).await,
            Venue::Kraken => crypto::kraken(http, symbol, window).await,
            Venue::Massive => vendors::massive(http, product.feed, symbol, window).await,
            Venue::Alpaca => vendors::alpaca(http, symbol, window).await,
            Venue::Bitstamp | Venue::Cme | Venue::Tradermade => bail!("the voter reads no {:?}", product.venue),
        }
    }

    /// The client of `venue`, if the voter reads it.
    fn client(&self, venue: Venue) -> Option<&Http> {
        match venue {
            Venue::Coinbase | Venue::CoinbaseExchange => self.coinbase.as_ref(),
            Venue::Kraken => self.kraken.as_ref(),
            Venue::Massive => self.massive.as_ref(),
            Venue::Alpaca => self.alpaca.as_ref(),
            Venue::Bitstamp | Venue::Cme | Venue::Tradermade => None,
        }
    }
}

impl Http {
    /// The client of the origin `base_url`, sending `auth` with every request and starting one at most every `pace`.
    /// Error cases:
    /// - a key is not a valid header value, the TLS roots do not load, the origin does not parse, or the client cannot
    ///   be built
    fn open(base_url: &str, auth: Vec<(HeaderName, ApiKey)>, pace: Duration) -> anyhow::Result<Self> {
        let roots = webpki_root_certs::TLS_SERVER_ROOT_CERTS
            .iter()
            .map(|cert| reqwest::Certificate::from_der(cert))
            .collect::<Result<Vec<_>, _>>()
            .context("loading the TLS roots")?;
        let mut headers = HeaderMap::new();
        headers
            .insert(USER_AGENT, HeaderValue::from_static(concat!("monkeytrading-engine/", env!("CARGO_PKG_VERSION"))));
        for (name, key) in auth {
            // Massive takes its key as a bearer token; Alpaca's headers carry it bare.
            let text = if name == AUTHORIZATION { format!("Bearer {}", key.expose()) } else { key.expose().to_owned() };
            let mut value = HeaderValue::from_str(&text).map_err(|_| anyhow::anyhow!("a key is not a header value"))?;
            value.set_sensitive(true);
            headers.insert(name, value);
        }
        let client = Client::builder()
            .tls_certs_only(roots)
            .default_headers(headers)
            .no_proxy()
            .redirect(redirect::Policy::none())
            .timeout(REQUEST_TIMEOUT)
            .connect_timeout(REQUEST_TIMEOUT)
            .build()
            .context("building a reference client")?;
        let base = base_url.trim_end_matches('/').to_owned();
        let origin = Url::parse(&base).with_context(|| format!("the origin {base}"))?;
        Ok(Self { client, origin, base, pace, last: Mutex::new(None) })
    }

    /// The URL of `path_and_query` at the origin.
    /// Error cases:
    /// - it does not parse
    fn at(&self, path_and_query: &str) -> anyhow::Result<Url> {
        Url::parse(&format!("{}{path_and_query}", self.base)).context("building a reference request")
    }

    /// One paced GET of `url`, on the origin alone, its JSON body read under the byte bound.
    /// Error cases:
    /// - the URL leaves the origin, the request fails or times out, the status is not success, or the body passes the
    ///   bound or is not JSON
    async fn get(&self, url: &Url) -> anyhow::Result<Value> {
        let own = url.scheme() == self.origin.scheme()
            && url.host_str() == self.origin.host_str()
            && url.port_or_known_default() == self.origin.port_or_known_default();
        ensure!(own, "a page of {} leaves its origin", url.path());
        let wait = {
            let mut last = self.last.lock().expect("the pace lock is never poisoned: nothing panics holding it");
            let now = Instant::now();
            let start = last.map_or(now, |at| (at + self.pace).max(now));
            *last = Some(start);
            start - now
        };
        tokio::time::sleep(wait).await;
        let span = url.path();
        let response = self.client.get(url.clone()).send().await.with_context(|| format!("fetching {span}"))?;
        let status = response.status();
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            bail!("fetching {span}: the venue's rate limit was passed");
        }
        ensure!(status.is_success(), "fetching {span}: HTTP {status}");
        let (mut body, mut chunks) = (Vec::new(), response.bytes_stream());
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk.with_context(|| format!("reading {span}"))?;
            ensure!(
                (body.len() + chunk.len()) as u64 <= MAX_RESPONSE_BYTES,
                "the answer to {span} passes {MAX_RESPONSE_BYTES} bytes"
            );
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).with_context(|| format!("parsing {span}"))
    }
}

/// The product the node config's connections name for `market` and `contract` under the quote source `source`: the
/// first connection whose venue quotes as that source and lists the instrument. None when no connection does.
pub(crate) fn product_of(
    venues: &VenuesSection,
    source: &str,
    market: MarketId,
    contract: Option<&str>,
) -> Option<Product> {
    venues.connections.iter().filter(|conn| conn.venue.name() == source).find_map(|conn| {
        let listed = conn.symbols.iter().find(|s| s.market == market && s.contract.as_deref() == contract)?;
        Some(Product { venue: conn.venue, symbol: listed.symbol.clone(), feed: feed_of(conn)? })
    })
}

/// What `conn`'s products are: Massive's by its feed's path.
fn feed_of(conn: &VenueConnection) -> Option<Feed> {
    match conn.venue {
        Venue::Coinbase | Venue::CoinbaseExchange | Venue::Kraken | Venue::Bitstamp => Some(Feed::Crypto),
        Venue::Alpaca => Some(Feed::Stocks),
        Venue::Cme => Some(Feed::Futures),
        Venue::Tradermade => Some(Feed::Forex),
        Venue::Massive => match Url::parse(&conn.url).ok()?.path() {
            "/forex" => Some(Feed::Forex),
            "/futures" => Some(Feed::Futures),
            "/stocks" => Some(Feed::Stocks),
            _ => None,
        },
    }
}

/// `text` as one path segment, with nothing that could change a request's path or query.
/// Error cases:
/// - it holds a character outside letters, digits, `-`, `_`, `.` and `:`
/// - it is empty or holds only dots. URL parsing resolves `.` and `..` as steps through the path, and an empty
///   segment doubles a slash.
pub(super) fn segment(text: &str) -> anyhow::Result<&str> {
    ensure!(
        text.chars().any(|c| c != '.')
            && text.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':')),
        "the symbol {text:?} is not one path segment"
    );
    Ok(text)
}

/// A decimal a venue sends as a JSON number or string, read exactly to the engine's precision.
/// Error cases:
/// - it is neither, or does not parse
fn decimal(value: &Value) -> anyhow::Result<Fixed> {
    let text = match value {
        Value::String(text) => text.clone(),
        // A number's shortest form round-trips; one in exponent form, which the fixed parser refuses, is read at the
        // nine places the engine keeps.
        Value::Number(number) => match number.to_string() {
            text if !text.contains(['e', 'E']) => text,
            _ => format!("{:.9}", number.as_f64().context("a price is not a number")?),
        },
        other => bail!("a price is {other}"),
    };
    text.parse().with_context(|| format!("the price {text:?} does not parse"))
}

/// A price a venue sends, which must be a valid input to the engine.
/// Error cases:
/// - it does not parse, or is not positive or past the engine's input range
fn price(value: &Value) -> anyhow::Result<Fixed> {
    let price = decimal(value)?;
    ensure!(price.is_valid_input(), "the price {price} is out of range");
    Ok(price)
}

/// What a quote's `bid` and `ask` give, as the node's feeds take them: their mid, or a side empty, as a zero price
/// shows, or the two crossed.
/// Error cases:
/// - a side is missing or does not parse
fn quoted(bid: Option<&Value>, ask: Option<&Value>) -> anyhow::Result<Quoted> {
    let bid = decimal(bid.context("a quote has no bid")?)?;
    let ask = decimal(ask.context("a quote has no ask")?)?;
    Ok(match (bid, ask) {
        (bid, ask) if !bid.is_valid_input() || !ask.is_valid_input() => Quoted::OneSided,
        (bid, ask) if bid > ask => Quoted::Crossed,
        (bid, ask) => Quoted::Mid((bid + ask).div_int(2)),
    })
}

/// The array `name` of `page`; an absent or null one is empty.
/// Error cases:
/// - it is neither an array, absent nor null
fn rows<'a>(page: &'a Value, name: &str) -> anyhow::Result<&'a [Value]> {
    match page.get(name) {
        None | Some(Value::Null) => Ok(&[]),
        Some(Value::Array(rows)) => Ok(rows),
        Some(other) => bail!("the page's {name} is {other}, not an array"),
    }
}

/// The pagination cursor `name` of `page`: none at the end of the series.
/// Error cases:
/// - it is neither absent, null nor text
fn cursor<'a>(page: &'a Value, name: &str) -> anyhow::Result<Option<&'a str>> {
    match page.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if text.is_empty() => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(other) => bail!("the page's {name} is {other}, not text"),
    }
}

/// The whole seconds at or before `ms`.
fn seconds_floor(ms: Millis) -> Millis {
    ms.div_euclid(1_000)
}

/// The whole seconds at or after `ms`.
fn seconds_ceil(ms: Millis) -> Millis {
    ms.div_euclid(1_000) + Millis::from(ms.rem_euclid(1_000) != 0)
}

/// `ms` as the nanoseconds a vendor's filters take.
fn nanos(ms: Millis) -> i128 {
    i128::from(ms) * 1_000_000
}

/// The RFC 3339 time, to the millisecond, of `ms`.
/// Error cases:
/// - it is out of range
fn rfc3339(ms: Millis) -> anyhow::Result<String> {
    let time = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms).context("a time is out of range")?;
    Ok(time.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

/// The milliseconds of the RFC 3339 time `value` holds.
/// Error cases:
/// - it is not text or not an RFC 3339 time
fn rfc3339_ms(value: Option<&Value>) -> anyhow::Result<Millis> {
    let text = value.and_then(Value::as_str).context("a time is not text")?;
    Ok(chrono::DateTime::parse_from_rfc3339(text).with_context(|| format!("the time {text:?}"))?.timestamp_millis())
}
