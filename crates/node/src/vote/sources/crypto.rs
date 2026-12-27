//! The crypto venues' public history. Coinbase's Advanced Trade market data: its trades between two Unix seconds
//! (`/api/v3/brokerage/market/products/{product}/ticker`), up to a page's limit, a full page split in two until each
//! part is whole, and its one-minute candles (`.../candles`). Kraken's trades from a time (`/0/public/Trades`), paged
//! forward by the `last` it answers, and its one-minute OHLC (`/0/public/OHLC`), which reaches back 720 minutes.

use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use engine_core::Fixed;
use engine_core::types::Millis;
use serde_json::Value;

use crate::vote::sources::{
    Http, Kind, MAX_PAGES, Range, Reference, Window, price, rfc3339_ms, rows, seconds_ceil, seconds_floor, segment,
};

/// The pace of Coinbase's requests, under its public limit of ten a second.
pub(super) const COINBASE_PACE: Duration = Duration::from_millis(200);
/// The pace of Kraken's, under its public counter's decay of one call every one to three seconds.
pub(super) const KRAKEN_PACE: Duration = Duration::from_millis(1_100);
/// The most trades one Coinbase request asks for: a page this full may have left some out.
const COINBASE_LIMIT: usize = 1_000;
/// The most requests one product's Coinbase trades take, splitting full pages.
const COINBASE_REQUESTS: usize = 64;

/// Coinbase's reference range for `product` within `window`: its trades, else its candles.
/// Error cases:
/// - the product is not one path segment, a request fails, an answer does not parse, or one second holds a full page
pub(super) async fn coinbase(http: &Http, product: &str, window: Window) -> anyhow::Result<Option<Reference>> {
    let product = segment(product)?;
    if let Some(trades) = coinbase_trades(http, product, window).await?.reference(Kind::Trades) {
        return Ok(Some(trades));
    }
    let path = format!(
        "/api/v3/brokerage/market/products/{product}/candles?start={}&end={}&granularity=ONE_MINUTE&limit=350",
        seconds_floor(window.from) - 60,
        seconds_ceil(window.to) + 60,
    );
    let page = http.get(&http.at(&path)?).await?;
    let mut range = Range::default();
    for candle in rows(&page, "candles")? {
        let start = integer(candle.get("start")).context("a Coinbase candle's start")?;
        if window.overlaps_minute(start.checked_mul(1_000).context("a candle's start is out of range")?) {
            range.take(field_price(candle, "low")?, field_price(candle, "high")?);
        }
    }
    Ok(range.reference(Kind::Candles))
}

/// Coinbase's trades of `product` within `window`, each counted once by its id.
/// Error cases:
/// - a request fails, an answer does not parse, one second holds a full page, or the splits pass the request bound
async fn coinbase_trades(http: &Http, product: &str, window: Window) -> anyhow::Result<Range> {
    let mut spans = vec![(seconds_floor(window.from), seconds_ceil(window.to) + 1)];
    let (mut range, mut seen, mut requests) = (Range::default(), BTreeSet::new(), 0);
    while let Some((start, end)) = spans.pop() {
        requests += 1;
        ensure!(requests <= COINBASE_REQUESTS, "{product}'s trades take more than {COINBASE_REQUESTS} requests");
        let path = format!(
            "/api/v3/brokerage/market/products/{product}/ticker?limit={COINBASE_LIMIT}&start={start}&end={end}"
        );
        let page = http.get(&http.at(&path)?).await?;
        let trades = rows(&page, "trades")?;
        if trades.len() >= COINBASE_LIMIT {
            ensure!(end - start > 1, "{product} printed {COINBASE_LIMIT} trades or more in the second from {start}");
            let middle = start + (end - start) / 2;
            spans.extend([(start, middle), (middle, end)]);
            continue;
        }
        for trade in trades {
            let id = trade.get("trade_id").and_then(Value::as_str).context("a Coinbase trade has no trade_id")?;
            let at = rfc3339_ms(trade.get("time")).context("a Coinbase trade's time")?;
            if window.holds(at) && seen.insert(id.to_owned()) {
                let price = field_price(trade, "price")?;
                range.take(price, price);
            }
        }
    }
    Ok(range)
}

/// Kraken's reference range for its WebSocket symbol `symbol` within `window`: its trades, else its one-minute OHLC.
/// Error cases:
/// - the symbol has no REST pair, a request fails, an answer does not parse or names an error, or the trades pass
///   the page bound
pub(super) async fn kraken(http: &Http, symbol: &str, window: Window) -> anyhow::Result<Option<Reference>> {
    let pair = kraken_pair(symbol)?;
    let mut range = Range::default();
    let mut since = u128::try_from(window.from).context("a window before the epoch")? * 1_000_000;
    for page in 0.. {
        ensure!(page < MAX_PAGES, "{pair}'s trades run past {MAX_PAGES} pages");
        let answer = http.get(&http.at(&format!("/0/public/Trades?pair={pair}&since={since}&count=1000"))?).await?;
        let (trades, last) = kraken_result(&answer)?;
        let last: u128 = last.and_then(Value::as_str).context("Kraken's trades name no last")?.parse()?;
        let mut past = false;
        for trade in trades {
            let at = kraken_ms(trade.get(2)).context("a Kraken trade's time")?;
            past |= at > window.to;
            if window.holds(at) {
                let price = trade.get(0).context("a Kraken trade has no price").and_then(price)?;
                range.take(price, price);
            }
        }
        if trades.is_empty() || past || last <= since {
            break;
        }
        since = last;
    }
    if let Some(trades) = range.reference(Kind::Trades) {
        return Ok(Some(trades));
    }
    let since = seconds_floor(window.from) - 120;
    let answer = http.get(&http.at(&format!("/0/public/OHLC?pair={pair}&interval=1&since={since}"))?).await?;
    let mut range = Range::default();
    for candle in kraken_result(&answer)?.0 {
        let start = integer(candle.get(0)).context("a Kraken candle's time")?;
        if window.overlaps_minute(start.checked_mul(1_000).context("a candle's time is out of range")?) {
            let side = |at: usize| candle.get(at).context("a Kraken candle is short").and_then(price);
            range.take(side(3)?, side(2)?);
        }
    }
    Ok(range.reference(Kind::Candles))
}

/// The REST pair of Kraken's WebSocket symbol, as `BTC/USD` reads `XBTUSD`: the slash dropped and bitcoin and dogecoin
/// under Kraken's own codes.
/// Error cases:
/// - the symbol is not a base and a quote around one slash
pub(super) fn kraken_pair(symbol: &str) -> anyhow::Result<String> {
    let (base, quote) = symbol.split_once('/').with_context(|| format!("{symbol:?} is not a Kraken base/quote"))?;
    let base = match base {
        "BTC" => "XBT",
        "DOGE" => "XDG",
        base => base,
    };
    Ok(segment(&format!("{base}{quote}"))?.to_owned())
}

/// The rows of a Kraken answer's one pair, and its `last`.
/// Error cases:
/// - it names an error, or holds no result or no pair's rows
fn kraken_result(answer: &Value) -> anyhow::Result<(&[Value], Option<&Value>)> {
    if let Some(errors) = answer.get("error").and_then(Value::as_array).filter(|errors| !errors.is_empty()) {
        bail!("Kraken answers {errors:?}");
    }
    let result = answer.get("result").and_then(Value::as_object).context("Kraken's answer holds no result")?;
    let rows = result
        .iter()
        .find_map(|(key, value)| (key != "last").then_some(value))
        .and_then(Value::as_array)
        .context("Kraken's answer holds no pair")?;
    Ok((rows, result.get("last")))
}

/// The milliseconds of a Kraken time, seconds with a fraction, read from its decimal text and never through a float.
/// Error cases:
/// - it is absent or not such a number
fn kraken_ms(value: Option<&Value>) -> anyhow::Result<Millis> {
    let text = match value.context("a time is absent")? {
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        other => bail!("a time is {other}"),
    };
    let (seconds, fraction) = text.split_once('.').unwrap_or((&text, ""));
    ensure!(fraction.bytes().all(|b| b.is_ascii_digit()), "the time {text} is not plain seconds");
    let millis: Millis = format!("{:0<3}", &fraction[..fraction.len().min(3)]).parse()?;
    let seconds: Millis = seconds.parse().with_context(|| format!("the time {text}"))?;
    seconds.checked_mul(1_000).and_then(|ms| ms.checked_add(millis)).context("a time is out of range")
}

/// An integer a venue sends as a JSON number or its text.
/// Error cases:
/// - it is absent or neither
fn integer(value: Option<&Value>) -> anyhow::Result<Millis> {
    match value.context("an integer is absent")? {
        Value::Number(number) => number.as_i64().context("not an integer"),
        Value::String(text) => text.parse().with_context(|| format!("{text:?} is not an integer")),
        other => bail!("{other} is not an integer"),
    }
}

/// The price in `row`'s field `name`.
/// Error cases:
/// - it is absent or not a valid price
fn field_price(row: &Value, name: &str) -> anyhow::Result<Fixed> {
    row.get(name).with_context(|| format!("a row has no {name}")).and_then(price)
}
