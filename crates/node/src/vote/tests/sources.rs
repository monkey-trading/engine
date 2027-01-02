//! Each venue's history against a loopback stand-in serving its answers' shapes: trades or quote mids within the
//! window, else candles or bars overlapping it, else nothing; the keys in headers; and paging, split full pages and
//! one-sided or crossed quotes, a crossed quote among others counting for nothing and a window quoted only crossed
//! giving no reference, its bars unread.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::get;
use serde_json::{Value, json};

use crate::config::Venue;
use crate::test_support::scratch_dir;
use crate::vote::config::{AlpacaSource, MassiveSource, PublicSource, SourcesSection};
use crate::vote::sources::{Feed, Kind, Product, Reference, Sources, Window};
use crate::vote::tests::{TS, fixed, serve};

/// A request's query parameters.
type Params = Query<BTreeMap<String, String>>;
/// Kraken's stand-in: its trades by time, its OHLC, and whether it answers no trades.
type KrakenState = (Vec<(i64, Value)>, Value, Arc<Mutex<bool>>);

/// The window of 30 s either side of `TS`.
const WINDOW: Window = Window { from: TS - 30_000, to: TS + 30_000 };

fn product(venue: Venue, symbol: &str, feed: Feed) -> Product {
    Product { venue, symbol: symbol.to_owned(), feed }
}

fn reference(kind: Kind, lo: &str, hi: &str, points: usize) -> Option<Reference> {
    Some(Reference { kind, lo: fixed(lo), hi: fixed(hi), points })
}

/// The `n`th of 1,500 Coinbase trades 40 ms apart across the window, its price 100 plus `n` thousandths.
pub(crate) fn coinbase_trade(n: i64) -> (i64, Value) {
    let ms = WINDOW.from + n * 40;
    let time = chrono::DateTime::from_timestamp_millis(ms).unwrap().to_rfc3339();
    (ms, json!({"trade_id": n.to_string(), "price": format!("{}", 100_000 + n), "size": "0.1", "time": time}))
}

/// Coinbase's stand-in: `trades` by time, answering the newest `limit` of a span, as a page that may leave some out;
/// and `candles`.
pub(crate) async fn coinbase(trades: Vec<(i64, Value)>, candles: Value) -> (String, Arc<Mutex<u32>>) {
    let requests = Arc::new(Mutex::new(0));
    let counted = requests.clone();
    let app = axum::Router::new()
        .route(
            "/api/v3/brokerage/market/products/{product}/ticker",
            get(move |Path(product): Path<String>, Query(q): Params| {
                *counted.lock().unwrap() += 1;
                let (start, end, limit) = (q["start"].parse::<i64>().unwrap(), q["end"].parse::<i64>().unwrap(), 1_000);
                assert_eq!((product.as_str(), q["limit"].as_str()), ("BTC-USD", "1000"));
                let mut page: Vec<Value> = trades
                    .iter()
                    .filter(|(ms, _)| (start * 1_000..=end * 1_000).contains(ms))
                    .map(|(_, trade)| trade.clone())
                    .collect();
                page.reverse();
                page.truncate(limit);
                async move { Json(json!({"trades": page, "best_bid": "", "best_ask": ""})) }
            }),
        )
        .route(
            "/api/v3/brokerage/market/products/{product}/candles",
            get(move |Query(q): Params| {
                assert_eq!(q["granularity"], "ONE_MINUTE");
                let candles = candles.clone();
                async move { Json(candles) }
            }),
        );
    (serve(app).await, requests)
}

pub(crate) fn public(base_url: &str) -> Option<PublicSource> {
    Some(PublicSource { base_url: base_url.to_owned() })
}

/// A symbol that is empty or holds only dots is rejected, since URL parsing would move the request to another path.
#[test]
fn a_symbol_of_dots_or_nothing_is_rejected() {
    for symbol in ["", ".", "..", "..."] {
        assert!(crate::vote::sources::segment(symbol).is_err(), "{symbol:?}");
    }
    assert!(crate::vote::sources::segment("BTC-USD").is_ok() && crate::vote::sources::segment("C:EURUSD").is_ok());
}

#[tokio::test]
async fn coinbase_trades_split_a_full_page_until_every_trade_in_the_window_is_read() {
    // Prices rise with time, so a page of only the newest trades would miss the window's lowest price.
    let (url, requests) = coinbase((0..1_500).map(coinbase_trade).collect(), json!({})).await;
    let sources = Sources::open(&SourcesSection { coinbase: public(&url), ..SourcesSection::default() }).unwrap();
    let read = sources.reference(&product(Venue::Coinbase, "BTC-USD", Feed::Crypto), WINDOW).await.unwrap();
    assert_eq!(read, reference(Kind::Trades, "100000", "101499", 1_500));
    assert!(*requests.lock().unwrap() >= 3, "the full first page was split");
}

#[tokio::test]
async fn coinbase_falls_back_to_the_candles_overlapping_the_window_then_to_nothing() {
    let minute = |start: i64, low: &str, high: &str| json!({"start": (start / 1_000).to_string(), "low": low, "high": high, "open": low, "close": high, "volume": "1"});
    let first = WINDOW.from - WINDOW.from.rem_euclid(60_000);
    let candles = json!({"candles": [
        minute(first - 60_000, "1", "999999"),
        minute(first, "99.5", "100.5"),
        minute(first + 60_000, "99", "100"),
        minute(WINDOW.to + 60_000, "1", "999999"),
    ]});
    let (url, _) = coinbase(Vec::new(), candles).await;
    let sources = Sources::open(&SourcesSection { coinbase: public(&url), ..SourcesSection::default() }).unwrap();
    let btc = product(Venue::CoinbaseExchange, "BTC-USD", Feed::Crypto);
    assert_eq!(sources.reference(&btc, WINDOW).await.unwrap(), reference(Kind::Candles, "99", "100.5", 2));
    let (url, _) = coinbase(Vec::new(), json!({"candles": []})).await;
    let sources = Sources::open(&SourcesSection { coinbase: public(&url), ..SourcesSection::default() }).unwrap();
    assert_eq!(sources.reference(&btc, WINDOW).await.unwrap(), None, "neither trades nor candles");
}

#[tokio::test]
async fn a_venue_that_fails_is_an_error_and_one_the_voter_does_not_read_is_refused() {
    let app = axum::Router::new().fallback(|| async { (axum::http::StatusCode::BAD_GATEWAY, "down") });
    let url = serve(app).await;
    let sources = Sources::open(&SourcesSection { coinbase: public(&url), ..SourcesSection::default() }).unwrap();
    let btc = product(Venue::Coinbase, "BTC-USD", Feed::Crypto);
    let failed = sources.reference(&btc, WINDOW).await.unwrap_err();
    assert!(format!("{failed:#}").contains("502"), "{failed:#}");
    assert!(!sources.reads(Venue::Kraken) && sources.reads(Venue::CoinbaseExchange));
    assert!(sources.reference(&product(Venue::Bitstamp, "btcusd", Feed::Crypto), WINDOW).await.is_err());
}

#[tokio::test]
async fn kraken_trades_page_forward_from_the_window_and_fall_back_to_its_ohlc() {
    let at = |ms: i64| format!("{}.{:03}5", ms / 1_000, ms % 1_000);
    // Two trades a page; one before the window, three in it, one after.
    let trades: Vec<(i64, Value)> =
        [(-40_000, "1"), (-30_000, "100.2"), (0, "100.4"), (30_000, "100.1"), (30_001, "999")]
            .iter()
            .map(|(offset, price)| {
                (TS + offset, json!([price, "0.5", at(TS + offset).parse::<f64>().unwrap(), "b", "l", "", 1]))
            })
            .collect();
    let ohlc = json!([[(WINDOW.from / 1_000) - 1, "1", "100.9", "99.9", "1", "1", "1", 3]]);
    let empty = Arc::new(Mutex::new(false));
    let state = (trades, ohlc, empty.clone());
    let app = axum::Router::new()
        .route(
            "/0/public/Trades",
            get(|State((trades, _, empty)): State<KrakenState>, Query(q): Params| async move {
                assert_eq!(q["pair"], "XBTUSD", "Kraken's REST pair for BTC/USD");
                let since: i64 = q["since"].parse().unwrap();
                let page: Vec<&(i64, Value)> = if *empty.lock().unwrap() {
                    Vec::new()
                } else {
                    trades.iter().filter(|(ms, _)| ms * 1_000_000 >= since).take(2).collect()
                };
                let last = page.last().map_or(since, |(ms, _)| ms * 1_000_000 + 1);
                let rows: Vec<Value> = page.iter().map(|(_, row)| row.clone()).collect();
                Json(json!({"error": [], "result": {"XXBTZUSD": rows, "last": last.to_string()}}))
            }),
        )
        .route(
            "/0/public/OHLC",
            get(|State((_, ohlc, _)): State<KrakenState>| async move {
                Json(json!({"error": [], "result": {"XXBTZUSD": ohlc, "last": 0}}))
            }),
        )
        .with_state(state);
    let url = serve(app).await;
    let sources = Sources::open(&SourcesSection { kraken: public(&url), ..SourcesSection::default() }).unwrap();
    let btc = product(Venue::Kraken, "BTC/USD", Feed::Crypto);
    assert_eq!(sources.reference(&btc, WINDOW).await.unwrap(), reference(Kind::Trades, "100.1", "100.4", 3));
    *empty.lock().unwrap() = true;
    assert_eq!(sources.reference(&btc, WINDOW).await.unwrap(), reference(Kind::Candles, "99.9", "100.9", 1));
}

/// Massive's stand-in: `quotes` by ticker in two pages, and `bars` by path, each checking the key.
async fn massive(quotes: BTreeMap<String, Vec<Value>>, bars: Value) -> String {
    let check = |headers: &HeaderMap| assert_eq!(headers["authorization"], "Bearer massive-key", "the key in a header");
    let quotes = Arc::new(quotes);
    let app = axum::Router::new()
        .route(
            "/v3/quotes/{ticker}",
            get({
                let quotes = quotes.clone();
                move |Path(ticker): Path<String>, Query(q): Params, headers: HeaderMap| {
                    check(&headers);
                    assert!(!q.values().any(|value| value.contains("massive-key")), "never the key in a URL");
                    let rows = quotes.get(&ticker).cloned().unwrap_or_default();
                    let host = headers["host"].to_str().unwrap().to_owned();
                    let body = match q.get("cursor") {
                        None if rows.len() > 1 => json!({"results": rows[..1], "next_url": format!("http://{host}/v3/quotes/{ticker}?cursor=2"), "status": "OK"}),
                        None => json!({"results": rows, "status": "OK"}),
                        Some(_) => json!({"results": rows[1..], "status": "OK"}),
                    };
                    async move { Json(body) }
                }
            }),
        )
        .route(
            "/futures/v1/quotes/{ticker}",
            get(move |Path(ticker): Path<String>, headers: HeaderMap| {
                check(&headers);
                let rows = quotes.get(&ticker).cloned().unwrap_or_default();
                async move { Json(json!({"results": rows, "status": "OK"})) }
            }),
        )
        .route(
            "/v2/aggs/ticker/{ticker}/range/1/minute/{from}/{to}",
            get(move |Path((ticker, _, _)): Path<(String, i64, i64)>, headers: HeaderMap| {
                check(&headers);
                let bars = bars.get(&ticker).cloned().unwrap_or(json!([]));
                async move { Json(json!({"results": bars, "status": "OK"})) }
            }),
        );
    serve(app).await
}

/// Returns the sources reading Massive at `url`, its key written in the scratch directory `name`. Each test names its
/// own, since tests run at once and a scratch directory is removed when it is created again.
fn massive_sources(url: &str, name: &str) -> Sources {
    let dir = scratch_dir(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("key"), "massive-key\n").unwrap();
    let massive = MassiveSource { base_url: url.to_owned(), api_key_file: dir.join("key") };
    Sources::open(&SourcesSection { massive: Some(massive), ..SourcesSection::default() }).unwrap()
}

#[tokio::test]
async fn massive_reads_quote_mids_of_each_feed_and_falls_back_to_its_bars() {
    let ns = |ms: i64| (ms as i128 * 1_000_000) as i64;
    let forex = vec![
        json!({"bid_price": 1.0841, "ask_price": 1.0843, "participant_timestamp": ns(TS - 1_000)}),
        json!({"bid_price": 0, "ask_price": 1.09, "participant_timestamp": ns(TS)}),
        json!({"bid_price": 1.0850, "ask_price": 1.0849, "participant_timestamp": ns(TS)}),
        json!({"bid_price": 1.0844, "ask_price": 1.0848, "participant_timestamp": ns(TS + 2_000)}),
    ];
    let futures = vec![json!({"bid_price": 5000.25, "ask_price": 5000.75, "timestamp": ns(TS)})];
    let quotes = BTreeMap::from([("C:EUR-USD".to_owned(), forex), ("ESZ6".to_owned(), futures)]);
    let bars = json!({"AAPL": [{"t": WINDOW.from - WINDOW.from.rem_euclid(60_000), "o": 250.1, "h": 250.5, "l": 249.9, "c": 250.25}]});
    let sources = massive_sources(&massive(quotes, bars).await, "vote-massive-key");
    let eur = product(Venue::Massive, "EUR-USD", Feed::Forex);
    // An empty side and a crossed book are no mid; the rest's mids are 1.0842 and 1.0846, across two pages.
    assert_eq!(sources.reference(&eur, WINDOW).await.unwrap(), reference(Kind::Quotes, "1.0842", "1.0846", 2));
    let es = product(Venue::Massive, "ESZ6", Feed::Futures);
    assert_eq!(sources.reference(&es, WINDOW).await.unwrap(), reference(Kind::Quotes, "5000.5", "5000.5", 1));
    let aapl = product(Venue::Massive, "AAPL", Feed::Stocks);
    assert_eq!(sources.reference(&aapl, WINDOW).await.unwrap(), reference(Kind::Bars, "249.9", "250.5", 1));
    let gbp = product(Venue::Massive, "GBP-USD", Feed::Forex);
    assert_eq!(sources.reference(&gbp, WINDOW).await.unwrap(), None, "neither quotes nor bars");
}

#[tokio::test]
async fn alpaca_reads_consolidated_quote_mids_paged_by_token_then_its_bars() {
    let time = |ms: i64| chrono::DateTime::from_timestamp_millis(ms).unwrap().to_rfc3339();
    let pages = [
        json!({"quotes": [{"t": time(TS), "bp": 250.0, "ap": 250.2}], "next_page_token": "next"}),
        json!({"quotes": [{"t": time(TS + 1), "bp": 250.4, "ap": 250.4}], "next_page_token": null}),
    ];
    let quoting = Arc::new(Mutex::new(true));
    let quotes_on = quoting.clone();
    let check = |headers: &HeaderMap| {
        assert_eq!(headers["apca-api-key-id"], "alpaca-id");
        assert_eq!(headers["apca-api-secret-key"], "alpaca-secret");
    };
    let app =
        axum::Router::new()
            .route(
                "/v2/stocks/{symbol}/quotes",
                get(move |Query(q): Params, headers: HeaderMap| {
                    check(&headers);
                    assert_eq!(q["feed"], "sip");
                    let page = match (*quotes_on.lock().unwrap(), q.get("page_token")) {
                        (false, _) => json!({"quotes": null, "next_page_token": null}),
                        (true, None) => pages[0].clone(),
                        (true, Some(_)) => pages[1].clone(),
                    };
                    async move { Json(page) }
                }),
            )
            .route(
                "/v2/stocks/{symbol}/bars",
                get(move |headers: HeaderMap| {
                    check(&headers);
                    let t = time(TS - TS.rem_euclid(60_000));
                    async move {
                        Json(json!({"bars": [{"t": t, "o": 1, "h": 251, "l": 249, "c": 1}], "next_page_token": null}))
                    }
                }),
            );
    let url = serve(app).await;
    let dir = scratch_dir("vote-alpaca-keys");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("id"), "alpaca-id").unwrap();
    std::fs::write(dir.join("secret"), "alpaca-secret").unwrap();
    let alpaca = AlpacaSource { base_url: url, key_id_file: dir.join("id"), secret_key_file: dir.join("secret") };
    let sources = Sources::open(&SourcesSection { alpaca: Some(alpaca), ..SourcesSection::default() }).unwrap();
    let aapl = product(Venue::Alpaca, "AAPL", Feed::Stocks);
    assert_eq!(sources.reference(&aapl, WINDOW).await.unwrap(), reference(Kind::Quotes, "250.1", "250.4", 2));
    *quoting.lock().unwrap() = false;
    assert_eq!(sources.reference(&aapl, WINDOW).await.unwrap(), reference(Kind::Bars, "249", "251", 1));
}

#[tokio::test]
async fn a_massive_window_quoted_only_crossed_gives_no_reference_and_its_bars_are_not_read() {
    let ns = |ms: i64| (ms as i128 * 1_000_000) as i64;
    let crossed = |ms: i64| json!({"bid_price": 1.27, "ask_price": 1.26, "participant_timestamp": ns(ms)});
    let one_sided = json!({"bid_price": 0, "ask_price": 0.66, "participant_timestamp": ns(TS)});
    let quotes = BTreeMap::from([
        ("C:GBP-USD".to_owned(), vec![crossed(TS - 1_000), crossed(TS + 1_000)]),
        ("C:AUD-USD".to_owned(), vec![crossed(TS), one_sided]),
    ]);
    let bar = |low: f64, high: f64| json!([{"t": WINDOW.from - WINDOW.from.rem_euclid(60_000), "l": low, "h": high}]);
    let bars = json!({"C:GBPUSD": bar(1.26, 1.27), "C:AUDUSD": bar(0.65, 0.66)});
    let sources = massive_sources(&massive(quotes, bars).await, "vote-massive-crossed");
    let gbp = product(Venue::Massive, "GBP-USD", Feed::Forex);
    assert_eq!(sources.reference(&gbp, WINDOW).await.unwrap(), None, "every quote crossed, across two pages");
    // A quote with a side empty is not crossed: with no mid, the bars are read as before.
    let aud = product(Venue::Massive, "AUD-USD", Feed::Forex);
    assert_eq!(sources.reference(&aud, WINDOW).await.unwrap(), reference(Kind::Bars, "0.65", "0.66", 1));
}

#[tokio::test]
async fn an_alpaca_window_quoted_only_crossed_gives_no_reference_and_a_crossed_quote_among_others_counts_for_nothing() {
    let time = |ms: i64| chrono::DateTime::from_timestamp_millis(ms).unwrap().to_rfc3339();
    let quotes = BTreeMap::from([
        ("AAPL", json!([{"t": time(TS), "bp": 250.0, "ap": 250.2}, {"t": time(TS + 1), "bp": 251.0, "ap": 250.0}])),
        ("MSFT", json!([{"t": time(TS), "bp": 421.0, "ap": 420.0}, {"t": time(TS + 1), "bp": 422.0, "ap": 420.5}])),
    ]);
    let app = axum::Router::new()
        .route(
            "/v2/stocks/{symbol}/quotes",
            get(move |Path(symbol): Path<String>| {
                let rows = quotes[symbol.as_str()].clone();
                async move { Json(json!({"quotes": rows, "next_page_token": null})) }
            }),
        )
        .route(
            "/v2/stocks/{symbol}/bars",
            get(move || {
                let t = time(TS - TS.rem_euclid(60_000));
                async move { Json(json!({"bars": [{"t": t, "l": 419, "h": 423}], "next_page_token": null})) }
            }),
        );
    let url = serve(app).await;
    let dir = scratch_dir("vote-alpaca-crossed");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("id"), "alpaca-id").unwrap();
    std::fs::write(dir.join("secret"), "alpaca-secret").unwrap();
    let alpaca = AlpacaSource { base_url: url, key_id_file: dir.join("id"), secret_key_file: dir.join("secret") };
    let sources = Sources::open(&SourcesSection { alpaca: Some(alpaca), ..SourcesSection::default() }).unwrap();
    let aapl = product(Venue::Alpaca, "AAPL", Feed::Stocks);
    let expected = reference(Kind::Quotes, "250.1", "250.1", 1);
    assert_eq!(sources.reference(&aapl, WINDOW).await.unwrap(), expected, "the crossed quote counts for nothing");
    let msft = product(Venue::Alpaca, "MSFT", Feed::Stocks);
    assert_eq!(sources.reference(&msft, WINDOW).await.unwrap(), None, "every quote crossed, and the bars not read");
}
