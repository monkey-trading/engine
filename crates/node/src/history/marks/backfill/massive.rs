//! This module reads Massive's REST API for aggregates, which Massive's documentation calls bars. It reads custom bars
//! for forex, such as `C:EURUSD`, and for stocks. It reads the futures aggregates endpoint for a contract, such as
//! `ESZ6`. Forex and stock bars carry `t` in milliseconds, and futures bars carry `window_start` in nanoseconds.
//!
//! The backfill uses these bars for the forex, futures and stocks markets that Massive's connections quote, as
//! `marks::backfill::sources` describes.
//!
//! This module does not decide which bars a market requests. `plan` decides that.

use anyhow::{Context, bail, ensure};
use engine_core::types::Millis;
use reqwest::Url;
use serde_json::Value;

use crate::history::marks::backfill::candles::price;
use crate::history::marks::backfill::vendor::{MAX_PAGES, Vendor, segment};
use crate::history::marks::backfill::{Candle, Kind};

/// A bar width that the aggregates endpoints accept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Minute,
    Hour,
}

impl Step {
    /// Returns the custom bars endpoints' name for the width.
    fn timespan(self) -> &'static str {
        match self {
            Step::Minute => "minute",
            Step::Hour => "hour",
        }
    }

    /// Returns the futures endpoint's name for the width.
    fn futures_resolution(self) -> &'static str {
        match self {
            Step::Minute => "1min",
            Step::Hour => "1hour",
        }
    }
}

/// Returns the bars of `symbol` whose windows start in [`from`, `to`), oldest first.
/// Error cases:
/// - a futures window does not fit in nanoseconds
/// - a request's URL cannot be built
/// - a request fails
/// - a page leaves the vendor's origin
/// - a page's pagination cursor is neither absent, null nor text
/// - a page's `next_url` is not a URL
/// - the request window needs more than `MAX_PAGES` pages
/// - a bar does not parse
/// - `between` fails
pub(super) async fn bars(
    vendor: &Vendor,
    (kind, symbol): (Kind, &str),
    step: Step,
    (from, to): (Millis, Millis),
    mut between: impl FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<Vec<Candle>> {
    let ticker = segment(symbol)?;
    let span = format!("{ticker} {} {from}..{to}", step.timespan());
    let mut url = match kind {
        Kind::Futures => Url::parse(&format!(
            "{}/futures/v1/aggs/{ticker}?resolution={}&window_start.gte={}&window_start.lt={}&limit=50000&sort=window_start.asc",
            vendor.base,
            step.futures_resolution(),
            from.checked_mul(1_000_000).context("futures start overflows nanoseconds")?,
            to.checked_mul(1_000_000).context("futures end overflows nanoseconds")?,
        )),
        _ => {
            let ticker = if kind == Kind::Forex { format!("C:{}", ticker.replace('-', "")) } else { ticker.to_owned() };
            // Both ends of the range are inclusive, so the last bucket before `to` ends the window.
            Url::parse(&format!(
                "{}/v2/aggs/ticker/{ticker}/range/1/{}/{from}/{}?adjusted=false&sort=asc&limit=50000",
                vendor.base,
                step.timespan(),
                to - 1,
            ))
        }
    }
    .with_context(|| format!("building the request for {span}"))?;
    let mut candles = Vec::new();
    for _ in 0..MAX_PAGES {
        let page = vendor.get(&url, &span, &mut between).await?;
        candles.extend(parse(&page, kind).with_context(|| format!("parsing {span}"))?);
        match super::vendor::cursor(&page, "next_url")? {
            Some(next) => url = Url::parse(next).context("the next page's URL")?,
            None => return Ok(candles),
        }
    }
    bail!("{span} runs past {MAX_PAGES} pages")
}

/// Returns the bars that a page holds. A page with no `results` holds none.
/// Error cases:
/// - `results` is not an array
/// - a bar lacks a field
/// - a time or price does not parse
/// - a price is outside the valid input range
/// - a bar's time is negative
fn parse(page: &Value, kind: Kind) -> anyhow::Result<Vec<Candle>> {
    let Some(results) = page.get("results") else { return Ok(Vec::new()) };
    let rows = results.as_array().context("results is not an array")?;
    let field = |row: &Value, name: &str| -> anyhow::Result<Value> {
        row.get(name).cloned().with_context(|| format!("a bar has no {name}"))
    };
    rows.iter()
        .map(|row| {
            let (time, names) = match kind {
                Kind::Futures => ("window_start", ["open", "high", "low", "close"]),
                _ => ("t", ["o", "h", "l", "c"]),
            };
            let raw = field(row, time)?.as_i64().context("a bar time is not an integer")?;
            ensure!(raw >= 0, "a bar time is negative");
            let ts = if kind == Kind::Futures { raw / 1_000_000 } else { raw };
            let [open, high, low, close] = names.map(|name| field(row, name).and_then(|v| price(&v)));
            Ok(Candle { ts, open: open?, high: high?, low: low?, close: close? })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forex_bars_read_milliseconds_and_futures_bars_nanoseconds() {
        let forex = serde_json::json!({"results": [{"t": 1_792_489_800_000i64, "o": 1.08435, "h": 1.0846, "l": 1.0841, "c": 1.0844}]});
        let bars = parse(&forex, Kind::Forex).unwrap();
        assert_eq!(bars[0].ts, 1_792_489_800_000);
        assert_eq!(bars[0].open, "1.084350000".parse().unwrap());
        let futures = serde_json::json!({"results": [{"window_start": 1_792_489_800_000_000_000i64, "open": 5000.25, "high": 5001, "low": 4999.5, "close": 5000.75}]});
        let bars = parse(&futures, Kind::Futures).unwrap();
        assert_eq!(bars[0].ts, 1_792_489_800_000);
        assert_eq!(bars[0].high, "5001".parse().unwrap());
    }

    #[test]
    fn a_page_with_no_results_is_empty_and_a_malformed_bar_is_refused() {
        assert!(parse(&serde_json::json!({"status": "OK"}), Kind::Stock).unwrap().is_empty());
        assert!(parse(&serde_json::json!({"results": [{"t": 1, "o": 1}]}), Kind::Stock).is_err());
        assert!(
            parse(&serde_json::json!({"results": [{"t": -1, "o": 1, "h": 1, "l": 1, "c": 1}]}), Kind::Stock).is_err()
        );
        assert!(parse(&serde_json::json!({"results": 3}), Kind::Stock).is_err());
    }
}
