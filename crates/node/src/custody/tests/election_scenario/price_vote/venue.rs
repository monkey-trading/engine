//! A loopback stand-in for Coinbase's published history of BTC-USD, as the voter reads it from Advanced Trade's public
//! market data: its trades between two Unix seconds, newest first, up to the page's limit, and no candles. The scenario
//! publishes the trades each quote is judged against, each stand-in a history of its own.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::get;
use engine_core::types::Millis;
use serde_json::{Value, json};

/// The trades published, each its time in milliseconds and its price.
type Trades = Arc<Mutex<Vec<(Millis, String)>>>;

/// A staker's own stand-in for Coinbase, at `url`.
pub(super) struct Venue {
    pub(super) url: String,
    trades: Trades,
}

impl Venue {
    /// Serves a stand-in with no trades on a loopback port.
    pub(super) async fn serve() -> Self {
        let trades = Trades::default();
        let app = axum::Router::new()
            .route("/api/v3/brokerage/market/products/{product}/ticker", get(ticker))
            .route(
                "/api/v3/brokerage/market/products/{product}/candles",
                get(|| async { Json(json!({"candles": []})) }),
            )
            .with_state(trades.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a loopback port");
        let url = format!("http://{}", listener.local_addr().expect("a bound port"));
        tokio::spawn(async move { axum::serve(listener, app).await.expect("the stand-in serves") });
        Self { url, trades }
    }

    /// Publishes trades at `price` every five seconds across the minute around `ts`, in milliseconds, after those
    /// before.
    pub(super) fn trade_around(&self, ts: u64, price: &str) {
        let ts = Millis::try_from(ts).expect("a quote's time");
        let mut trades = self.trades.lock().expect("no stand-in handler panics holding the trades");
        trades.extend((-6..=6).map(|step| (ts + step * 5_000, price.to_owned())));
    }
}

/// The trades of BTC-USD from `start` to `end`, Unix seconds, newest first, at most `limit`; any other product has none.
async fn ticker(
    State(trades): State<Trades>,
    Path(product): Path<String>,
    Query(query): Query<BTreeMap<String, String>>,
) -> Result<Json<Value>, StatusCode> {
    let bound = |name: &str| query.get(name).and_then(|value| value.parse::<i64>().ok()).ok_or(StatusCode::BAD_REQUEST);
    let (start, end, limit) = (bound("start")?, bound("end")?, bound("limit")?);
    let published = trades.lock().expect("no stand-in handler panics holding the trades").clone();
    let page: Vec<Value> = published
        .iter()
        .enumerate()
        .filter(|(_, (ms, _))| product == "BTC-USD" && (start * 1_000..=end * 1_000).contains(ms))
        .rev()
        .take(usize::try_from(limit).unwrap_or(0))
        .map(|(id, (ms, price))| {
            let time = chrono::DateTime::from_timestamp_millis(*ms).expect("a trade's time").to_rfc3339();
            json!({"trade_id": id.to_string(), "product_id": product, "price": price, "size": "0.1", "time": time})
        })
        .collect();
    Ok(Json(json!({"trades": page, "best_bid": "", "best_ask": ""})))
}
