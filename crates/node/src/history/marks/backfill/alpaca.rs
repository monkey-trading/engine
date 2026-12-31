//! This module reads Alpaca's historical stock bars on the consolidated feed, which Alpaca calls the SIP feed, from
//! `GET /v2/stocks/{symbol}/bars`. The bars are unadjusted, oldest first and paged by `next_page_token`. Each bar's
//! `t` is an RFC 3339 time.
//!
//! The backfill prefers these bars for a share that Alpaca's connection quotes, as `marks::backfill::sources`
//! describes.
//!
//! This module does not send the requests itself. `vendor`'s `Vendor` sends them, paced and authenticated.

use anyhow::{Context, bail, ensure};
use chrono::{DateTime, SecondsFormat, Utc};
use engine_core::types::Millis;
use reqwest::Url;
use serde_json::Value;

use crate::history::marks::backfill::Candle;
use crate::history::marks::backfill::candles::price;
use crate::history::marks::backfill::massive::Step;
use crate::history::marks::backfill::vendor::{MAX_PAGES, Vendor, segment};

/// Returns the bars of `symbol` that the endpoint answers for the window from `from` to `to`, oldest first. The request
/// passes `to`, rounded down to the second, as the endpoint's `end`, and the function drops no bar. A bar that starts
/// at `to` is therefore not excluded here, and `plan::rows` drops it.
/// Error cases:
/// - `from` or `to` is out of range for a time
/// - a request's URL cannot be built
/// - a request fails
/// - a page's pagination cursor is neither absent, null nor text
/// - the request window needs more than `MAX_PAGES` pages
/// - a bar does not parse
/// - `between` fails
pub(super) async fn bars(
    vendor: &Vendor,
    symbol: &str,
    step: Step,
    (from, to): (Millis, Millis),
    mut between: impl FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<Vec<Candle>> {
    let symbol = segment(symbol)?;
    let timeframe = match step {
        Step::Minute => "1Min",
        Step::Hour => "1Hour",
    };
    let stamp = |ms: Millis| {
        DateTime::<Utc>::from_timestamp_millis(ms)
            .context("a bar window is out of range")
            .map(|t| t.to_rfc3339_opts(SecondsFormat::Secs, true))
    };
    let base = format!(
        "{}/v2/stocks/{symbol}/bars?timeframe={timeframe}&start={}&end={}&limit=10000&feed=sip&adjustment=raw&sort=asc",
        vendor.base,
        stamp(from)?,
        stamp(to)?,
    );
    let span = format!("{symbol} {timeframe} {from}..{to}");
    let (mut candles, mut token) = (Vec::new(), None::<String>);
    for _ in 0..MAX_PAGES {
        let mut url = Url::parse(&base).with_context(|| format!("building the request for {span}"))?;
        if let Some(token) = &token {
            url.query_pairs_mut().append_pair("page_token", token);
        }
        let page = vendor.get(&url, &span, &mut between).await?;
        candles.extend(parse(&page).with_context(|| format!("parsing {span}"))?);
        match super::vendor::cursor(&page, "next_page_token")? {
            Some(next) => token = Some(next.to_owned()),
            None => return Ok(candles),
        }
    }
    bail!("{span} runs past {MAX_PAGES} pages")
}

/// Returns the bars that a page holds. For the single-symbol endpoint, `bars` is an array, or `null` when there are
/// no bars. A page with no `bars` field holds no bars. A page with `null` holds none either.
/// Error cases:
/// - `bars` is present, is not `null` and is not an array
/// - a bar lacks a field
/// - a bar's time or a price does not parse
/// - a price is outside the valid input range
/// - a bar's time is negative
fn parse(page: &Value) -> anyhow::Result<Vec<Candle>> {
    let rows = match page.get("bars") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(rows) => rows.as_array().context("bars is not an array")?,
    };
    rows.iter()
        .map(|row| {
            let field = |name: &str| row.get(name).with_context(|| format!("a bar has no {name}"));
            let time = field("t")?.as_str().context("a bar time is not text")?;
            let ts =
                DateTime::parse_from_rfc3339(time).with_context(|| format!("a bar time {time:?}"))?.timestamp_millis();
            ensure!(ts >= 0, "a bar time is negative");
            Ok(Candle {
                ts,
                open: price(field("o")?)?,
                high: price(field("h")?)?,
                low: price(field("l")?)?,
                close: price(field("c")?)?,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bars_read_rfc3339_times_and_a_null_page_is_empty() {
        let page = serde_json::json!({"bars": [{"t": "2026-12-17T14:30:00Z", "o": 250.1, "h": 250.5, "l": 249.9, "c": 250.25}], "next_page_token": null});
        let bars = parse(&page).unwrap();
        assert_eq!(bars[0].ts, 1_797_517_800_000);
        assert_eq!(bars[0].close, "250.250000000".parse().unwrap());
        assert!(parse(&serde_json::json!({"bars": null})).unwrap().is_empty());
        assert!(parse(&serde_json::json!({"bars": {"AAPL": []}})).is_err());
        assert!(parse(&serde_json::json!({"bars": [{"t": "yesterday", "o": 1, "h": 1, "l": 1, "c": 1}]})).is_err());
    }
}
