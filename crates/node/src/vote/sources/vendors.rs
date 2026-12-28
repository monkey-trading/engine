//! The vendors' keyed history, quote mids before bars, and no reference at all for a window quoted only crossed.
//! Massive's quotes, as mids, in a range of nanosecond times (`/v3/quotes/C:EUR-USD` for
//! forex, `/v3/quotes/{ticker}` for stocks, `/futures/v1/quotes/{contract}` for futures), and its one-minute
//! aggregates (`/v2/aggs/ticker/...` and `/futures/v1/aggs/{contract}`), each paged by its `next_url` on Massive's own
//! origin. Alpaca's consolidated (SIP) quotes and one-minute bars of a share (`/v2/stocks/{symbol}/quotes` and
//! `.../bars`), paged by `next_page_token`.

use std::time::Duration;

use anyhow::{Context, bail};
use engine_core::Fixed;
use reqwest::Url;
use serde_json::Value;

use crate::vote::sources::{
    Feed, FromQuotes, Http, Kind, MAX_PAGES, MINUTE_MS, Mids, Range, Reference, Window, cursor, nanos, price, quoted,
    rfc3339, rfc3339_ms, rows, segment,
};

/// The pace of Massive's requests: a hundred a minute, within its paid plans, which alone serve quotes.
pub(super) const MASSIVE_PACE: Duration = Duration::from_millis(600);
/// The pace of Alpaca's: 150 a minute, under its plans' 200.
pub(super) const ALPACA_PACE: Duration = Duration::from_millis(400);

/// Massive's reference range for `symbol`, a `feed` product, within `window`: its quote mids, else its bars; none
/// when it quoted the window only crossed.
/// Error cases:
/// - the symbol is not one path segment or not a Massive product, a request fails, an answer does not parse, or a
///   series passes the page bound
pub(super) async fn massive(
    http: &Http,
    feed: Feed,
    symbol: &str,
    window: Window,
) -> anyhow::Result<Option<Reference>> {
    let symbol = segment(symbol)?;
    let (from, to) = (nanos(window.from), nanos(window.to) + 999_999);
    let (path, stamp, sort) = match feed {
        Feed::Forex => (format!("/v3/quotes/C:{symbol}"), "participant_timestamp", "sort=timestamp&order=asc"),
        Feed::Stocks => (format!("/v3/quotes/{symbol}"), "sip_timestamp", "sort=timestamp&order=asc"),
        Feed::Futures => (format!("/futures/v1/quotes/{symbol}"), "timestamp", "sort=timestamp.asc"),
        Feed::Crypto => bail!("Massive serves no crypto product {symbol}"),
    };
    let first = http.at(&format!("{path}?timestamp.gte={from}&timestamp.lte={to}&limit=50000&{sort}"))?;
    let mut mids = Mids::default();
    for row in paged(http, first, "results").await? {
        let at = row.get(stamp).and_then(Value::as_i64).with_context(|| format!("a Massive quote has no {stamp}"))?;
        if window.holds(at.div_euclid(1_000_000)) {
            mids.take(quoted(row.get("bid_price"), row.get("ask_price"))?);
        }
    }
    match mids.given() {
        FromQuotes::Range(quotes) => return Ok(Some(quotes)),
        FromQuotes::Crossed => return Ok(None),
        FromQuotes::Bars => {}
    }
    let (first, stamp, names) = match feed {
        Feed::Futures => (
            format!(
                "/futures/v1/aggs/{symbol}?resolution=1min&window_start.gte={}&window_start.lt={}&limit=50000\
                 &sort=window_start.asc",
                nanos(window.from - MINUTE_MS),
                nanos(window.to + 1),
            ),
            "window_start",
            ("low", "high"),
        ),
        _ => {
            let ticker = if feed == Feed::Forex { format!("C:{}", symbol.replace('-', "")) } else { symbol.to_owned() };
            let span = format!("{}/{}", window.from - MINUTE_MS, window.to);
            (
                format!("/v2/aggs/ticker/{ticker}/range/1/minute/{span}?adjusted=false&sort=asc&limit=50000"),
                "t",
                ("l", "h"),
            )
        }
    };
    let mut range = Range::default();
    for bar in paged(http, http.at(&first)?, "results").await? {
        let raw = bar.get(stamp).and_then(Value::as_i64).with_context(|| format!("a Massive bar has no {stamp}"))?;
        let start = if feed == Feed::Futures { raw.div_euclid(1_000_000) } else { raw };
        if window.overlaps_minute(start) {
            range.take(field(&bar, names.0)?, field(&bar, names.1)?);
        }
    }
    Ok(range.reference(Kind::Bars))
}

/// Alpaca's reference range for the share `symbol` within `window`: its consolidated quote mids, else its bars; none
/// when it quoted the window only crossed.
/// Error cases:
/// - the symbol is not one path segment, a request fails, an answer does not parse, or a series passes the page bound
pub(super) async fn alpaca(http: &Http, symbol: &str, window: Window) -> anyhow::Result<Option<Reference>> {
    let symbol = segment(symbol)?;
    let (start, end) = (rfc3339(window.from)?, rfc3339(window.to)?);
    let quotes = format!("/v2/stocks/{symbol}/quotes?start={start}&end={end}&limit=10000&feed=sip&sort=asc");
    let mut mids = Mids::default();
    for quote in tokens(http, &quotes, "quotes").await? {
        if window.holds(rfc3339_ms(quote.get("t")).context("an Alpaca quote's time")?) {
            mids.take(quoted(quote.get("bp"), quote.get("ap"))?);
        }
    }
    match mids.given() {
        FromQuotes::Range(quotes) => return Ok(Some(quotes)),
        FromQuotes::Crossed => return Ok(None),
        FromQuotes::Bars => {}
    }
    let start = rfc3339(window.from - MINUTE_MS)?;
    let bars = format!(
        "/v2/stocks/{symbol}/bars?timeframe=1Min&start={start}&end={end}&limit=10000&feed=sip&adjustment=raw&sort=asc"
    );
    let mut range = Range::default();
    for bar in tokens(http, &bars, "bars").await? {
        if window.overlaps_minute(rfc3339_ms(bar.get("t")).context("an Alpaca bar's time")?) {
            range.take(field(&bar, "l")?, field(&bar, "h")?);
        }
    }
    Ok(range.reference(Kind::Bars))
}

/// Every row of `name` in the series from `first`, following each page's `next_url`.
/// Error cases:
/// - a request fails, a page does not parse, or the series passes the page bound
async fn paged(http: &Http, first: Url, name: &str) -> anyhow::Result<Vec<Value>> {
    let (mut url, mut all) = (first, Vec::new());
    for _ in 0..MAX_PAGES {
        let page = http.get(&url).await?;
        all.extend_from_slice(rows(&page, name)?);
        match cursor(&page, "next_url")? {
            Some(next) => url = Url::parse(next).context("a page's next_url")?,
            None => return Ok(all),
        }
    }
    bail!("{} runs past {MAX_PAGES} pages", url.path())
}

/// Every row of `name` in the series at `path`, following each page's `next_page_token`.
/// Error cases:
/// - a request fails, a page does not parse, or the series passes the page bound
async fn tokens(http: &Http, path: &str, name: &str) -> anyhow::Result<Vec<Value>> {
    let (mut token, mut all) = (None::<String>, Vec::new());
    for _ in 0..MAX_PAGES {
        let mut url = http.at(path)?;
        if let Some(token) = &token {
            url.query_pairs_mut().append_pair("page_token", token);
        }
        let page = http.get(&url).await?;
        all.extend_from_slice(rows(&page, name)?);
        match cursor(&page, "next_page_token")? {
            Some(next) => token = Some(next.to_owned()),
            None => return Ok(all),
        }
    }
    bail!("{} runs past {MAX_PAGES} pages", path.split('?').next().unwrap_or(path))
}

/// The price in `row`'s field `name`.
/// Error cases:
/// - it is absent or not a valid price
fn field(row: &Value, name: &str) -> anyhow::Result<Fixed> {
    row.get(name).with_context(|| format!("a bar has no {name}")).and_then(price)
}
