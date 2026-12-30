//! The published histories read in turn, one a venue a poll: reads that keep failing ahead of a suspect leave it its
//! turn, one far outside the record is read ahead of a flood of quotes near its edge and takes the place of one of
//! them past the cap, and a venue's longest read finishes at its production pace while another venue is read beside it.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::Query;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use engine_core::price::SourceQuote;
use serde_json::json;

use super::*;
use crate::metrics::SourceLabel;
use crate::test_support::capture_alerts_and_resolutions;
use crate::vote::{MassiveSource, PublicSource};

/// The pages of Massive's quotes the stand-in serves, past the 14 four reads sharing its pace could each reach in 30 s.
const PAGES: usize = 15;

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
    serve(app).await
}

/// Massive's stand-in: EUR-USD's quotes, one a page in `PAGES` pages, each a mid of 1.0842 at `TS`.
async fn massive() -> String {
    let app = axum::Router::new().route(
        "/v3/quotes/{ticker}",
        get(|Query(query): Query<BTreeMap<String, String>>, headers: HeaderMap| async move {
            let page: usize = query.get("cursor").map_or(1, |cursor| cursor.parse().unwrap());
            let at = i64::try_from(i128::from(TS) * 1_000_000).unwrap();
            let quote = json!({"bid_price": 1.0841, "ask_price": 1.0843, "participant_timestamp": at});
            let host = headers["host"].to_str().unwrap().to_owned();
            let next = format!("http://{host}/v3/quotes/C:EUR-USD?cursor={}", page + 1);
            Json(match page < PAGES {
                true => json!({"results": [quote], "next_url": next}),
                false => json!({"results": [quote]}),
            })
        }),
    );
    serve(app).await
}

/// Serves `app` on a loopback port: its origin.
async fn serve(app: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test]
async fn a_suspect_due_its_history_is_read_within_a_poll_for_each_due_of_its_venue_whatever_their_reads_do() {
    let dir = data_dir("watch-quotes-history-turns");
    let sources = SourcesSection { coinbase: Some(PublicSource { base_url: coinbase().await }), ..Default::default() };
    let mut checker = checker_reading(&dir, false, &sources);
    let unread = |seq| Suspect { seq, progress: Progress::default(), ..judged(3, false) };
    // Four whose windows' trades fail to read, ahead of one whose window's trades read.
    checker.suspects.extend((10..14).map(unread));
    let window = (TS - 10_000, TS + 50_000);
    checker.suspects.push(Suspect { ts: TS as u64 + 20_000, window_from: window.0, window_to: window.1, ..unread(14) });
    let fake = Fake::holding(&[]);
    let history =
        |checker: &Checker| checker.suspects.iter().find(|suspect| suspect.seq == 14).unwrap().progress.history.clone();
    for _ in 0..4 {
        poll(&mut checker, &fake, &[]).await;
    }
    assert_eq!(history(&checker), None, "one read of the venue a poll, each of the four ahead of it once");
    let failing = checker.suspects.iter().filter(|suspect| suspect.seq < 14);
    assert!(failing.clone().all(|suspect| suspect.progress.history.is_none()), "the others fail to read");
    assert!(failing.into_iter().all(|suspect| suspect.progress.history_tried_ms.is_some()), "each tried in turn");
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(history(&checker), Some(("100".into(), "100".into())), "read in the fifth poll");
}

#[tokio::test]
async fn a_quote_far_outside_takes_a_near_ones_place_and_its_history_is_asked_for_first() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-history-flood");
    let sources = SourcesSection { coinbase: Some(PublicSource { base_url: coinbase().await }), ..Default::default() };
    let mut checker = checker_reading(&dir, false, &sources);
    let quote = |mid| SourceQuote { source: "coinbase".into(), mid: fixed(mid), ts: TS, contract: None };
    let logged = |seq, mid| (Logged { seq, stamp: TS, market: BTC, quote: quote(mid) }, Some(AssetClass::Crypto));
    // A flood of quotes just past the tolerance fills the market and source's suspects; one far outside follows, then
    // one more near the edge.
    let far = 100 + MAX_PER_SOURCE as u64;
    checker.queue((100..far).map(|seq| logged(seq, "102.4")).chain([logged(far, "110"), logged(far + 1, "102.4")]));
    let fake = Fake::holding(&[]);
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(checker.suspects.len(), MAX_PER_SOURCE);
    assert!(checker.suspects.iter().any(|suspect| suspect.seq == far), "the far one kept");
    let tried = checker.suspects.iter().filter(|suspect| suspect.progress.history_tried_ms.is_some());
    assert_eq!(tried.map(|suspect| suspect.seq).collect::<Vec<_>>(), [far], "and its history asked for first");
    let coinbase = SourceLabel { market: BTC.to_string(), source: "coinbase".into() };
    let unchecked = checker.metrics.unchecked.get_or_create(&coinbase).get();
    assert_eq!(unchecked, 2, "the near one whose place it took, and the last near one");
    let dropped: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok())
        .filter(|alert| alert["alert"] == "watch_quotes_dropped")
        .collect();
    assert_eq!(dropped.len(), 1, "{dropped:?}");
    assert_eq!((dropped[0]["market"].as_str(), dropped[0]["source"].as_str()), ("1", "coinbase"));
    assert!(dropped[0]["message"].starts_with("2 quotes from coinbase for market 1"), "{}", dropped[0]["message"]);
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(resolved(&mut resolutions, "watch_quotes_dropped").len(), 1, "a poll that drops none resolves it");
}

#[tokio::test]
async fn among_suspects_never_asked_for_the_one_furthest_outside_is_asked_for_first() {
    let dir = data_dir("watch-quotes-history-furthest");
    let sources = SourcesSection { coinbase: Some(PublicSource { base_url: coinbase().await }), ..Default::default() };
    let mut checker = checker_reading(&dir, false, &sources);
    let unread = |seq, mid: &str| Suspect { seq, mid: mid.into(), progress: Progress::default(), ..judged(3, false) };
    checker.suspects.extend((10..20).map(|seq| unread(seq, "102.4")));
    checker.suspects.push(unread(20, "110"));
    poll(&mut checker, &Fake::holding(&[]), &[]).await;
    let tried = checker.suspects.iter().filter(|suspect| suspect.progress.history_tried_ms.is_some());
    assert_eq!(tried.map(|suspect| suspect.seq).collect::<Vec<_>>(), [20]);
}

#[tokio::test]
async fn a_venues_long_read_finishes_at_its_pace_and_another_venue_is_read_beside_it() {
    let dir = data_dir("watch-quotes-history-venues");
    let key = dir.join("massive.key");
    std::fs::write(&key, "massive-key\n").unwrap();
    let sources = SourcesSection {
        coinbase: Some(PublicSource { base_url: coinbase().await }),
        massive: Some(MassiveSource { base_url: massive().await, api_key_file: key }),
        ..Default::default()
    };
    let mut checker = checker_with(&dir, false, Sources::open_paced(&sources).unwrap());
    // Two EUR-USD quotes of Massive, and a BTC quote of Coinbase, each due its history.
    let eur = |seq| Suspect {
        seq,
        market: 10,
        source: "massive".into(),
        mid: "1.2".into(),
        class: AssetClass::Fx,
        tolerance_bps: 10,
        record: ("1.08".into(), "1.09".into()),
        progress: Progress::default(),
        ..judged(3, false)
    };
    checker.suspects.extend([eur(30), eur(31)]);
    let window = (TS - 10_000, TS + 50_000);
    let btc =
        Suspect { seq: 32, ts: TS as u64 + 20_000, window_from: window.0, window_to: window.1, ..judged(3, false) };
    checker.suspects.push(Suspect { progress: Progress::default(), ..btc });
    let started = Instant::now();
    poll(&mut checker, &Fake::holding(&[]), &[]).await;
    let took = started.elapsed();
    let progress = |seq: u64| checker.suspects.iter().find(|suspect| suspect.seq == seq).unwrap().progress.clone();
    assert_eq!(progress(30).history, Some(("1.0842".into(), "1.0842".into())), "all {PAGES} pages read");
    assert!(took >= Duration::from_millis(600 * (PAGES as u64 - 1)), "at Massive's pace: {took:?}");
    assert_eq!(progress(31).history_tried_ms, None, "Massive's second read waits for the next poll");
    assert_eq!(progress(32).history, Some(("100".into(), "100".into())), "Coinbase read in the same poll");
}
