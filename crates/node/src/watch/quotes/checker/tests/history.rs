//! The published histories read in turn: reads that keep failing ahead of a suspect leave it its turn.

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::Query;
use axum::http::StatusCode;
use axum::routing::get;
use serde_json::json;

use super::*;
use crate::vote::PublicSource;

/// Coinbase's stand-in: its trades of a window that ends before `TS` plus 40 s fail to read, and those of a later one
/// are one trade at 100, 20 s past `TS`.
async fn coinbase() -> String {
    let app = axum::Router::new()
        .route(
            "/api/v3/brokerage/market/products/{product}/ticker",
            get(|Query(query): Query<BTreeMap<String, String>>| async move {
                let end: i64 = query["end"].parse().unwrap();
                if end < (TS + 40_000) / 1_000 {
                    return Err(StatusCode::SERVICE_UNAVAILABLE);
                }
                let time = chrono::DateTime::from_timestamp_millis(TS + 20_000).unwrap().to_rfc3339();
                Ok(Json(json!({"trades": [{"trade_id": "1", "price": "100", "size": "1", "time": time}]})))
            }),
        )
        .route("/api/v3/brokerage/market/products/{product}/candles", get(|| async { Json(json!({"candles": []})) }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test]
async fn a_suspect_due_its_history_is_read_within_two_polls_whatever_the_reads_ahead_of_it_do() {
    let dir = data_dir("watch-quotes-history-turns");
    let sources = SourcesSection { coinbase: Some(PublicSource { base_url: coinbase().await }), ..Default::default() };
    let mut checker = checker_reading(&dir, false, &sources);
    let unread = |seq| Suspect { seq, progress: Progress::default(), ..judged(3, false) };
    // Four whose windows' trades fail to read, ahead of one whose window's trades read.
    checker.suspects.extend((10..14).map(unread));
    let window = (TS - 10_000, TS + 50_000);
    checker.suspects.push(Suspect { ts: TS as u64 + 20_000, window_from: window.0, window_to: window.1, ..unread(14) });
    let fake = Fake::holding(&[]);
    for _ in 0..2 {
        poll(&mut checker, &fake, &[]).await;
    }
    let read = checker.suspects.iter().find(|suspect| suspect.seq == 14).expect("kept");
    assert_eq!(read.progress.history, Some(("100".into(), "100".into())), "read in the second poll");
    let failing = checker.suspects.iter().filter(|suspect| suspect.seq < 14);
    assert!(failing.clone().all(|suspect| suspect.progress.history.is_none()), "the others fail to read");
    assert!(failing.into_iter().all(|suspect| suspect.progress.history_tried_ms.is_some()), "each tried in turn");
}
