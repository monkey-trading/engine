//! The marks backfill's dev scenario, on loopback stand-ins for Coinbase's candles, Massive's aggregates and
//! Alpaca's bars, on deterministic time with isolated temporary state: a crypto, an FX, a futures (across a roll)
//! and a share market each serve `/v1/markets/{id}/marks` with depth from its provider's bars, every bucket
//! stated as seeded from a provider, and a log mark then takes over its own bucket.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::get;
use serde_json::{Value, json};

use super::page;
use crate::clock::Clock;
use crate::clock::test_clock::TestClock;
use crate::config::{
    ApiKey, BackfillSection, FeedProvider, FeedsSection, KeyPairSection, SecretName, VendorBackfill, Venue,
    VenueConnection, VenueSymbol, VenuesSection,
};
use crate::history::marks::store::Store;
use crate::history::marks::{Keys, Retentions, run, sources};
use crate::test_support::{TestSequencer, dev_config, scratch_dir, sources_of, wait_for};

/// Tuesday 2026-10-20 19:50 UTC, ten minutes before the US share session's close, when every market is open.
const NOW: i64 = 1_792_525_800_000;
const MINUTE: i64 = 60_000;
const HOUR: i64 = 3_600_000;
const DAY: i64 = 86_400_000;
/// The futures market rolls from ESU6 onto ESZ6 thirty minutes before now.
const ROLL_AT: i64 = NOW - 30 * MINUTE;
/// ESU6 trades this far below ESZ6, so the roll's gap is -7.
const BASIS: i64 = 7;

/// Three fresh venue quotes for `market` at `ts`, which the engine's median takes.
fn prices(market: u32, ts: i64, mid: &str) -> engine_core::command::Command {
    let quotes = sources_of(market)
        .iter()
        .map(|source| engine_core::price::SourceQuote {
            source: (*source).to_owned(),
            mid: mid.parse().unwrap(),
            ts,
            contract: None,
        })
        .collect();
    engine_core::command::Command::Prices { market, quotes }
}

/// What the stand-ins saw: the vendor, the request's path and whether its key rode in a header or a URL.
type Seen = Arc<Mutex<Vec<(&'static str, String, bool, bool)>>>;

async fn serve(app: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// Bucket starts of `step` from `from` up to `to`, as a provider answers a window.
fn buckets(from: i64, to: i64, step: i64) -> impl Iterator<Item = i64> {
    let first = from - from.rem_euclid(step);
    (0..).map(move |n| first + n * step).take_while(move |t| *t <= to)
}

fn step_of(span: &str) -> i64 {
    match span {
        "minute" | "1min" | "1Min" => MINUTE,
        "hour" | "1hour" | "1Hour" => HOUR,
        _ => DAY,
    }
}

/// A price that rises a unit a minute, so a bucket's place in time shows in its value.
fn price(base: i64, t: i64) -> i64 {
    base + (t - NOW) / MINUTE
}

async fn coinbase() -> String {
    serve(axum::Router::new().route(
        "/products/BTC-USD/candles",
        get(|Query(q): Query<BTreeMap<String, String>>| async move {
            let granularity: i64 = q["granularity"].parse().unwrap();
            let (start, end) = (&q["start"], &q["end"]);
            let ms = |text: &str| chrono::DateTime::parse_from_rfc3339(text).unwrap().timestamp_millis();
            let rows: Vec<Value> = buckets(ms(start), ms(end), granularity * 1000)
                .map(|t| {
                    json!([
                        t / 1000,
                        price(67_000, t).to_string(),
                        price(67_000, t).to_string(),
                        price(67_000, t).to_string(),
                        price(67_000, t).to_string(),
                        "1"
                    ])
                })
                .collect();
            Json(rows)
        }),
    ))
    .await
}

async fn massive(seen: Seen) -> String {
    let forex = |State(seen): State<Seen>,
                 Path(p): Path<Vec<String>>,
                 Query(q): Query<BTreeMap<String, String>>,
                 h: HeaderMap| async move {
        seen.lock().unwrap().push((
            "massive",
            p[0].to_string(),
            h.contains_key("authorization"),
            q.contains_key("apiKey"),
        ));
        let (step, from, to): (i64, i64, i64) = (step_of(&p[2]), p[3].parse().unwrap(), p[4].parse().unwrap());
        // Massive's stock bars are never asked for: Alpaca serves the share.
        let base = if p[0] == "C:EURUSD" { 10_000 } else { 1 };
        let results: Vec<Value> = buckets(from, to, step)
            .map(
                |t| json!({"t": t, "o": price(base, t), "h": price(base, t), "l": price(base, t), "c": price(base, t)}),
            )
            .collect();
        Json(json!({"results": results, "status": "OK"}))
    };
    let futures = |State(seen): State<Seen>,
                   Path(ticker): Path<String>,
                   Query(q): Query<BTreeMap<String, String>>,
                   h: HeaderMap| async move {
        seen.lock().unwrap().push((
            "massive",
            ticker.clone(),
            h.contains_key("authorization"),
            q.contains_key("apiKey"),
        ));
        let step = step_of(&q["resolution"]);
        let (from, to): (i64, i64) = (
            q["window_start.gte"].parse::<i64>().unwrap() / 1_000_000,
            q["window_start.lt"].parse::<i64>().unwrap() / 1_000_000,
        );
        let level = if ticker == "ESU6" { 50_000 - BASIS } else { 50_000 };
        let results: Vec<Value> = buckets(from, to - 1, step)
            .map(|t| json!({"window_start": t * 1_000_000, "open": price(level, t), "high": price(level, t), "low": price(level, t), "close": price(level, t)}))
            .collect();
        Json(json!({"results": results, "status": "OK"}))
    };
    serve(
        axum::Router::new()
            .route("/v2/aggs/ticker/{ticker}/range/{multiplier}/{span}/{from}/{to}", get(forex))
            .route("/futures/v1/aggs/{ticker}", get(futures))
            .with_state(seen),
    )
    .await
}

async fn alpaca(seen: Seen) -> String {
    let bars = |State(seen): State<Seen>,
                Path(symbol): Path<String>,
                Query(q): Query<BTreeMap<String, String>>,
                h: HeaderMap| async move {
        seen.lock().unwrap().push((
            "alpaca",
            symbol,
            h.contains_key("apca-api-key-id") && q["feed"] == "sip",
            q.keys().any(|k| k.to_lowercase().contains("key")),
        ));
        let ms = |text: &str| chrono::DateTime::parse_from_rfc3339(text).unwrap().timestamp_millis();
        let step = step_of(&q["timeframe"]);
        let bars: Vec<Value> = buckets(ms(&q["start"]), ms(&q["end"]), step)
            .map(|t| {
                let at = chrono::DateTime::from_timestamp_millis(t)
                    .unwrap()
                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                json!({"t": at, "o": price(10_000, t), "h": price(10_000, t), "l": price(10_000, t), "c": price(10_000, t)})
            })
            .collect();
        Json(json!({"bars": bars, "next_page_token": null}))
    };
    serve(axum::Router::new().route("/v2/stocks/{symbol}/bars", get(bars)).with_state(seen)).await
}

fn vendor(base_url: &str) -> VendorBackfill {
    VendorBackfill {
        base_url: base_url.to_owned(),
        requests_per_minute: 60_000,
        depth_1m: Duration::from_secs(3_600),
        depth_1h: Duration::from_secs(6 * 3_600),
        depth_1d: Duration::from_secs(3 * 86_400),
    }
}

fn feeds() -> FeedsSection {
    let secret = |name: &str| SecretName::try_from(name.to_owned()).unwrap();
    let conn = |venue, url: &str, symbols: &[(u32, &str)]| {
        let mut conn = VenueConnection::public(
            venue,
            url.to_owned(),
            symbols
                .iter()
                .map(|(market, symbol)| VenueSymbol { market: *market, symbol: (*symbol).to_owned(), contract: None })
                .collect(),
        );
        match venue {
            Venue::Massive => conn.api_key_secret = Some(secret("massive_api_key")),
            Venue::Alpaca => {
                conn.key_pair = Some(KeyPairSection {
                    key_id_env: None,
                    secret_key_env: None,
                    key_id_secret: Some(secret("alpaca_key_id")),
                    secret_key_secret: Some(secret("alpaca_secret_key")),
                })
            }
            _ => {}
        }
        conn
    };
    let ms = Duration::from_millis;
    FeedsSection {
        provider: FeedProvider::Venues,
        interval: ms(250),
        mock_mids: Vec::new(),
        venues: Some(VenuesSection {
            quoted_from: None,
            timeout: ms(10_000),
            reconnect_min: ms(500),
            reconnect_max: ms(30_000),
            stale_after: ms(1_000),
            min_quote_spacing: ms(10),
            ping_interval: ms(1_000),
            max_delay: ms(2_000),
            connections: vec![
                conn(Venue::Coinbase, "wss://advanced-trade-ws.coinbase.com", &[(1, "BTC-USD")]),
                conn(Venue::Massive, "wss://socket.massive.com/forex", &[(10, "EUR-USD")]),
                conn(Venue::Massive, "wss://socket.massive.com/futures", &[(20, "ESU6"), (20, "ESZ6")]),
                conn(Venue::Massive, "wss://socket.massive.com/stocks", &[(40, "AAPL")]),
                conn(Venue::Alpaca, "wss://stream.data.alpaca.markets/v2/sip", &[(40, "AAPL")]),
            ],
        }),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dev_scenario_every_market_class_backfills_from_its_provider_and_states_its_provenance() {
    let seen = Seen::default();
    let (coinbase_url, massive_url, alpaca_url) =
        (coinbase().await, massive(seen.clone()).await, alpaca(seen.clone()).await);
    let backfill = BackfillSection {
        enabled: true,
        base_url: coinbase_url,
        depth_1m: Duration::from_secs(3_600),
        depth_1h: Duration::from_secs(6 * 3_600),
        depth_1d: Duration::from_secs(3 * 86_400),
        massive: Some(vendor(&massive_url)),
        alpaca: Some(vendor(&alpaca_url)),
    };
    let keys = Keys {
        massive: Some(ApiKey::obtained("massive-test-key".into())),
        alpaca: Some((ApiKey::obtained("alpaca-test-id".into()), ApiKey::obtained("alpaca-test-secret".into()))),
    };
    let sources = sources(&feeds(), &backfill, &keys);
    assert_eq!(sources.len(), 4, "a crypto, an FX, a futures and a share market map: {sources:?}");

    // The US 500 lists two contracts, rolled onto ESZ6 half an hour ago.
    let mut genesis = dev_config().genesis;
    let us500 = genesis.markets.iter_mut().find(|market| market.id == 20).unwrap();
    let from = |ms: i64| chrono::DateTime::from_timestamp_millis(ms).unwrap();
    us500.contracts = vec![
        engine_core::futures::FuturesContract { contract: "ESU6".into(), from: from(NOW - 90 * DAY) },
        engine_core::futures::FuturesContract { contract: "ESZ6".into(), from: from(ROLL_AT) },
    ];
    // Each of its sources quotes both under their codes.
    for source in &mut us500.sources {
        source.contracts = ["ESU6", "ESZ6"].map(|code| (code.to_owned(), code.to_owned())).into();
    }
    let clock = Arc::new(TestClock::at(NOW));
    let mut node = TestSequencer::start_listing(&scratch_dir("marks-scenario-log"), 1024, clock.clone(), genesis);
    let store = Store::open_in(&scratch_dir("marks-scenario-cache"), Retentions::defaults(), [0x42; 32]).unwrap();
    let reader = store.reader();
    let task = tokio::spawn(run::run(
        store,
        node.tx.downgrade(),
        Some(backfill),
        (sources, keys),
        run::Live::new(node.take_marks()),
        Default::default(),
    ));
    // A first command, on another market than the one the last step marks, gives the engine the time the backfill
    // anchors on.
    node.submit(prices(2, clock.now_ms(), "3000")).await;
    let mut state = super::super::tests::api_state(true).0;
    state.marks = reader;
    let addr = super::super::tests::serve_state(state).await;

    let entries = |market: u32, resolution: &'static str| async move {
        page(addr, &format!("/v1/markets/{market}/marks?resolution={resolution}&limit=2000")).await.1["entries"].clone()
    };
    for market in [1, 10, 20, 40, 41] {
        wait_for(&format!("market {market}'s depth"), async {
            while entries(market, "1d").await.as_array().is_some_and(|rows| rows.len() < 2) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
    }
    // Every series of every market has depth, and every bucket says it was seeded from a provider.
    for market in [1, 10, 20, 40, 41] {
        for (resolution, least) in [("1m", 60), ("1h", 6), ("1d", 2)] {
            let rows = entries(market, resolution).await;
            let rows = rows.as_array().unwrap();
            assert!(rows.len() >= least, "market {market} {resolution} has {} buckets, not {least}", rows.len());
            assert!(rows.iter().all(|row| row["provenance"] == "seeded_from_provider"), "market {market} {resolution}");
        }
    }
    let close_at =
        |rows: &Value, ts: i64| rows.as_array().unwrap().iter().find(|row| row["ts"] == ts).unwrap()["close"].clone();
    // Crypto from Coinbase, FX from Massive's forex bars, and the share from Alpaca's, not Massive's.
    let btc = entries(1, "1m").await;
    assert_eq!(close_at(&btc, NOW - 5 * MINUTE), "66995");
    assert_eq!(close_at(&entries(10, "1m").await, NOW - 5 * MINUTE), "9995");
    assert_eq!(close_at(&entries(40, "1m").await, NOW - 5 * MINUTE), "9995");
    // A knock-out market, which no feed quotes, has its underlying's history.
    assert_eq!(close_at(&entries(41, "1m").await, NOW - 5 * MINUTE), "66995");
    // The futures market: ESZ6's own bars after the roll, ESU6's before it, moved up by the roll's gap.
    let es = entries(20, "1m").await;
    assert_eq!(close_at(&es, NOW - 5 * MINUTE), "49995");
    assert_eq!(
        close_at(&es, ROLL_AT - MINUTE),
        (price(50_000, ROLL_AT - MINUTE)).to_string(),
        "ESU6 shifted onto ESZ6's level"
    );
    assert_eq!(close_at(&es, ROLL_AT), price(50_000, ROLL_AT).to_string());

    // The providers saw the connections' keys in headers, none in a URL, and Massive was never asked for a share.
    let seen = seen.lock().unwrap().clone();
    assert!(seen.iter().all(|(_, _, header, in_url)| *header && !in_url), "{seen:?}");
    assert!(seen.iter().filter(|(vendor, ..)| *vendor == "massive").all(|(_, path, ..)| path != "AAPL"), "{seen:?}");
    assert!(seen.iter().any(|(vendor, path, ..)| *vendor == "alpaca" && path == "AAPL"));
    assert!(["C:EURUSD", "ESU6", "ESZ6"].iter().all(|t| seen.iter().any(|(_, path, ..)| path == t)), "{seen:?}");

    // A log mark takes over its own bucket and no other: BTC-USD's bucket of now is seeded until its first mark.
    let before = entries(1, "1m").await;
    let at_now = |rows: &Value| rows.as_array().unwrap().iter().find(|row| row["ts"] == NOW).cloned().unwrap();
    assert_eq!(
        (at_now(&before)["provenance"].clone(), at_now(&before)["close"].clone()),
        ("seeded_from_provider".into(), "67000".into())
    );
    clock.advance(Duration::from_secs(2));
    node.submit(prices(1, clock.now_ms(), "68000")).await;
    wait_for("the log mark", async {
        while at_now(&entries(1, "1m").await)["close"] != "68000" {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    let after = entries(1, "1m").await;
    assert_eq!(at_now(&after)["provenance"], "log_derived");
    let others: Vec<&Value> = after.as_array().unwrap().iter().filter(|row| row["ts"] != NOW).collect();
    assert!(others.iter().all(|row| row["provenance"] == "seeded_from_provider"), "no other bucket changes hands");
    assert_eq!(others.len(), before.as_array().unwrap().len() - 1);
    node.stop().await;
    task.await.unwrap().unwrap();
}
