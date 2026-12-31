//! This module serves the scenario's stand-ins for Kraken.
//!
//! Loopback stand-ins serve Kraken's book stream, one for the node and one for the watcher. Another serves Kraken's
//! published trades. All of them draw from one true price of each market at each time. The node's stream carries the
//! true books, except for the moments when the scenario forges them 40 bps above the true price. The watcher's stream
//! never carries forged books. Nor do the published trades that every voter and the watcher read.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::Json;
use axum::extract::Query;
use axum::routing::get;
use engine_core::types::{MarketId, Millis};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::time::interval;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;

use crate::clock::Clock;
use crate::feeds::tests::fake::kraken_books;

/// The markets that the scenario prices. Each has its Kraken symbol, its true price's centre and swing, and half of the
/// spread that its books carry.
const MARKETS: [(MarketId, &str, f64, f64, f64); 2] =
    [(1, "BTC/USD", 100_000.0, 30.0, 5.0), (2, "ETH/USD", 4_000.0, 2.5, 1.0)];
/// How long the true price stands still, 10 s. A venue's books move, and a quote is judged against a range rather than
/// a point.
const STEP_MS: Millis = 10_000;
/// The period of the true price's swing, four minutes.
const PERIOD_MS: f64 = 240_000.0;
/// How often a stand-in sends its books, every 200 ms.
const BOOK_EVERY: Duration = Duration::from_millis(200);
/// How far above the true price the forged BTC-USD book lies, 40 bps. That is far past crypto's tolerance of 15 bps.
const FORGED_BPS: f64 = 40.0;
/// How far ahead of a request's `since` the published trades run, 100 s. `PUBLISHED_EVERY_MS` is how far apart they
/// are, 1 s.
const PUBLISHED_SPAN_MS: i64 = 100_000;
const PUBLISHED_EVERY_MS: i64 = 1_000;

/// Returns the true mid of `market` at `ms`, in steps of half a unit, which a book's price prints exactly.
pub(super) fn truth(market: MarketId, ms: Millis) -> f64 {
    let (_, _, centre, swing, _) =
        MARKETS.iter().find(|row| row.0 == market).copied().expect("a market the scenario prices");
    let at = (ms.div_euclid(STEP_MS) * STEP_MS) as f64;
    let mid = centre + swing * (std::f64::consts::TAU * at / PERIOD_MS).sin();
    (mid * 2.0).round() / 2.0
}

/// Returns the forged mid of BTC-USD at `ms`, which is the true mid 40 bps up, rounded to a whole unit.
pub(super) fn forged(ms: Millis) -> f64 {
    (truth(1, ms) * (1.0 + FORGED_BPS / 10_000.0)).round()
}

/// The stand-ins that the node and the watcher read.
pub(super) struct Feeds {
    /// The URL at which the node's connection reaches its stand-in.
    pub node_url: String,
    /// The URL at which the watcher's connection reaches its own stand-in.
    pub watcher_url: String,
    /// While this flag is set, the node's stand-in sends the forged BTC-USD book.
    pub forging: Arc<AtomicBool>,
    /// The origin from which Kraken's published trades are read.
    pub history_url: String,
}

impl Feeds {
    /// Serves the book stand-ins, timestamping each book by `clock`, and the published trades.
    pub(super) async fn serve(clock: Arc<dyn Clock>) -> Self {
        let forging = Arc::new(AtomicBool::new(false));
        let node_url = stream(clock.clone(), Some(forging.clone())).await;
        let watcher_url = stream(clock, None).await;
        Self { node_url, watcher_url, forging, history_url: history().await }
    }
}

/// Returns the books of both markets as of `ms`, with BTC-USD's book forged when `forge` is set.
fn books(ms: Millis, forge: bool) -> Vec<String> {
    MARKETS
        .iter()
        .map(|&(market, symbol, _, _, half)| {
            let mid = if forge && market == 1 { forged(ms) } else { truth(market, ms) };
            kraken_books(symbol, &[(&format!("{}", mid - half), &format!("{}", mid + half), ms)])
        })
        .collect()
}

/// Serves a loopback WebSocket that sends every connection both markets' books each `BOOK_EVERY`, and returns its
/// `ws://` URL. The books are forged while `forging` is set.
async fn stream(clock: Arc<dyn Clock>, forging: Option<Arc<AtomicBool>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a loopback port");
    let url = format!("ws://{}", listener.local_addr().expect("a bound port"));
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let (clock, forging) = (clock.clone(), forging.clone());
            tokio::spawn(async move {
                let Ok(mut ws) = accept_async(tcp).await else { return };
                let mut every = interval(BOOK_EVERY);
                loop {
                    tokio::select! {
                        read = ws.next() => {
                            if !matches!(read, Some(Ok(_))) {
                                return;
                            }
                        }
                        _ = every.tick() => {
                            let forge = forging.as_ref().is_some_and(|forging| forging.load(Ordering::SeqCst));
                            for book in books(clock.now_ms(), forge) {
                                if ws.send(Message::text(book)).await.is_err() {
                                    return;
                                }
                            }
                        }
                    }
                }
            });
        }
    });
    url
}

/// Serves Kraken's public trades in the form in which the voter and the watcher read them, and returns its origin. It
/// serves a trade every second from the request's time, at the true price at that time, newest last, for the pair that
/// the request names. It serves no candles.
async fn history() -> String {
    let app = axum::Router::new()
        .route(
            "/0/public/Trades",
            get(|Query(query): Query<BTreeMap<String, String>>| async move {
                let since: i64 = query["since"].parse().expect("a time in nanoseconds");
                let (market, key) = match query["pair"].as_str() {
                    "XBTUSD" => (1, "XXBTZUSD"),
                    "ETHUSD" => (2, "XETHZUSD"),
                    other => panic!("the scenario publishes no trades of {other}"),
                };
                let first =
                    (since / 1_000_000 + PUBLISHED_EVERY_MS - 1).div_euclid(PUBLISHED_EVERY_MS) * PUBLISHED_EVERY_MS;
                let times = (first..=first + PUBLISHED_SPAN_MS).step_by(PUBLISHED_EVERY_MS as usize);
                let rows: Vec<Value> = times
                    .map(|ms| {
                        let time = format!("{}.{:03}", ms / 1_000, ms % 1_000);
                        json!([format!("{}", truth(market, ms)), "0.5", time, "b", "l", "", 1])
                    })
                    .collect();
                let last = (first + PUBLISHED_SPAN_MS) * 1_000_000 + 1;
                Json(json!({"error": [], "result": {key: rows, "last": last.to_string()}}))
            }),
        )
        .route("/0/public/OHLC", get(|| async { Json(json!({"error": [], "result": {"XXBTZUSD": [], "last": 0}})) }));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a loopback port");
    let url = format!("http://{}", listener.local_addr().expect("a bound port"));
    tokio::spawn(async move { axum::serve(listener, app).await.expect("the stand-in serves") });
    url
}
