//! These tests check the provider backfill. They cover the venue's candles wire shape, window paging, source mapping
//! and the endpoint's request against a loopback stand-in. They also check that a slow page cannot stall the
//! live-sample service.

use std::collections::BTreeMap;
use std::time::Duration;

use engine_core::Fixed;

use super::candles::{parse_candles, windows};
use super::{Candle, Candles, Keys, Listing, Providers, Source, StoreFault, seed_market, service_live, sources};
use crate::config::{BackfillSection, FeedProvider, FeedsSection, Venue, VenueConnection, VenueSymbol};
use crate::history::marks::run::{FLUSH_EVERY, Live, QUEUE};
use crate::history::marks::store::Store;
use crate::history::marks::{Report, Resolution, Retentions};
use crate::test_support::scratch_dir;

/// Two wire rows, with columns in the venue's order: time, low, high, open, close, volume.
const ROWS: &str = r#"[
    [1792489800, "2370.1", "2380.5", "2375.2", "2378.9", "12.5"],
    [1792489740, 2368.2, 2376.4, 2371.0, 2375.2, 10.1]
]"#;

#[test]
fn the_wire_rows_parse_newest_first() {
    let candles = parse_candles(ROWS).unwrap();
    assert_eq!(
        candles,
        [
            Candle {
                ts: 1_792_489_800_000,
                open: fixed("2375.2"),
                high: fixed("2380.5"),
                low: fixed("2370.1"),
                close: fixed("2378.9")
            },
            Candle {
                ts: 1_792_489_740_000,
                open: fixed("2371.0"),
                high: fixed("2376.4"),
                low: fixed("2368.2"),
                close: fixed("2375.2")
            },
        ]
    );
}

#[test]
fn malformed_rows_are_refused_not_guessed() {
    let cases = [
        r#"[["not-a-time", "1", "1", "1", "1", "1"]]"#,
        r#"[[-1, "1", "1", "1", "1", "1"]]"#,
        r#"[[1, "1", "1", "1", "1"]]"#,
        r#"[[1, "1", "1", "1", "1", "1", "1"]]"#,
        r#"[[1, true, "1", "1", "1", "1"]]"#,
        r#"[[1, "nan-ish", "1", "1", "1", "1"]]"#,
        r#"[[1, "0.0000000001", "1", "1", "1", "1"]]"#,
        r#"[[1, "100000000000000000000000000000000000000000", "1", "1", "1", "1"]]"#,
        r#"{"channel":"candles"}"#,
        r#"[1, 2, 3]"#,
        "not json",
    ];
    for case in cases {
        assert!(parse_candles(case).is_err(), "parsed {case}");
    }
}

#[test]
fn windows_page_backwards_without_overlap() {
    let now = 1_792_489_800_000;
    // A page holds 300 candles, so one page covers a depth of ten minutes at one-minute granularity. The page ends at
    // `now` and starts at the oldest bucket.
    let one_page = windows(now, 10 * 60_000, 60_000);
    assert_eq!(one_page, [(now - 10 * 60_000, now)], "the page starts at the oldest bucket");
    // Five hundred buckets need two pages. The second page ends one bucket before the first page's oldest bucket, and
    // the depth's oldest bucket clamps where it starts.
    let two_pages = windows(now, 500 * 60_000, 60_000);
    assert_eq!(two_pages.len(), 2);
    assert_eq!(two_pages[0], (now - 299 * 60_000, now));
    assert_eq!(two_pages[1], (now - 500 * 60_000, now - 300 * 60_000));
    // The pages step backwards without overlap. The second page's end sits one bucket before the first page's start,
    // and no page starts before the depth's oldest bucket.
    assert_eq!(two_pages[1].1, two_pages[0].0 - 60_000);
    assert!(two_pages.iter().all(|&(start, _)| start >= now - 500 * 60_000));
}

#[test]
fn only_coinbase_connections_backfill() {
    let mapped = sources(&venue_feeds(), &coinbase_only(), &Keys::default());
    assert_eq!(
        mapped,
        BTreeMap::from([(1, Source::coinbase("BTC-USD")), (2, Source::coinbase("ETH-USD")),]),
        "the venue without a candles adapter maps nothing"
    );
    let mut mock_only = venue_feeds();
    mock_only.venues = None;
    assert!(sources(&mock_only, &coinbase_only(), &Keys::default()).is_empty());
}

fn coinbase_only() -> BackfillSection {
    BackfillSection {
        enabled: true,
        base_url: "https://api.exchange.coinbase.com".to_owned(),
        depth_1m: Duration::from_secs(60),
        depth_1h: Duration::from_secs(60),
        depth_1d: Duration::from_secs(60),
        massive: None,
        alpaca: None,
    }
}

/// Returns feeds over two venues, one with a candles adapter and one without.
fn venue_feeds() -> FeedsSection {
    FeedsSection {
        provider: FeedProvider::Venues,
        interval: std::time::Duration::from_millis(250),
        mock_mids: Vec::new(),
        venues: Some(crate::config::VenuesSection {
            quoted_from: None,
            timeout: std::time::Duration::from_secs(10),
            reconnect_min: std::time::Duration::from_millis(500),
            reconnect_max: std::time::Duration::from_secs(30),
            stale_after: std::time::Duration::from_secs(1),
            min_quote_spacing: std::time::Duration::from_millis(10),
            ping_interval: std::time::Duration::from_secs(1),
            max_delay: std::time::Duration::from_secs(2),
            connections: vec![
                VenueConnection {
                    venue: Venue::Coinbase,
                    url: "wss://advanced-trade-ws.coinbase.com".to_owned(),
                    api_key_env: None,
                    api_key_secret: None,
                    oauth: None,
                    key_pair: None,
                    warm: None,
                    stamp_margin: None,
                    symbols: vec![
                        VenueSymbol { market: 1, symbol: "BTC-USD".to_owned(), contract: None },
                        VenueSymbol { market: 2, symbol: "ETH-USD".to_owned(), contract: None },
                    ],
                },
                VenueConnection {
                    venue: Venue::Kraken,
                    url: "wss://ws.kraken.com/v2".to_owned(),
                    api_key_env: None,
                    api_key_secret: None,
                    oauth: None,
                    key_pair: None,
                    warm: None,
                    stamp_margin: None,
                    symbols: vec![VenueSymbol { market: 1, symbol: "BTC/USD".to_owned(), contract: None }],
                },
            ],
        }),
    }
}

/// A candles request against a loopback stand-in returns its parsed rows.
#[tokio::test]
async fn fetch_asks_the_stand_in_and_parses_its_rows() {
    let app = axum::Router::new().route(
        "/products/BTC-USD/candles",
        axum::routing::get(|query: axum::extract::Query<BTreeMap<String, String>>| async move {
            assert_eq!(query.get("granularity").map(String::as_str), Some("60"));
            axum::Json(serde_json::json!([[1792489800, "2370.1", "2380.5", "2375.2", "2378.9", "12.5"]]))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let candles = Candles::new(&format!("http://{addr}")).unwrap();
    let rows = candles.fetch_with("BTC-USD", 60, 1_792_489_740_000, 1_792_489_800_000, None, || Ok(())).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].close, fixed("2378.9"));
}

/// A symbol that is empty or holds only dots is rejected before any request, since URL parsing would move the request
/// to another path. The base URL has no listener, so a request that went out would fail with another error.
#[tokio::test]
async fn a_symbol_of_dots_or_nothing_is_rejected_before_any_request() {
    let candles = Candles::new("http://127.0.0.1:1").unwrap();
    for symbol in ["", ".", "..", "..."] {
        let error = candles.fetch_with(symbol, 60, 1_792_489_740_000, 1_792_489_800_000, None, || Ok(())).await;
        let error = format!("{:#}", error.unwrap_err());
        assert!(error.contains("not one safe path segment"), "{symbol:?}: {error}");
        assert!(super::vendor::segment(symbol).is_err(), "{symbol:?}");
    }
    assert!(super::vendor::segment("BRK.B").is_ok() && super::vendor::segment("C:EURUSD").is_ok());
}

/// The venue rejects a request without a User-Agent with HTTP 400, so every fetch sends one.
#[tokio::test]
async fn fetch_sends_a_user_agent() {
    let app = axum::Router::new().route(
        "/products/BTC-USD/candles",
        axum::routing::get(|headers: axum::http::HeaderMap| async move {
            let agent = headers.get(axum::http::header::USER_AGENT).and_then(|v| v.to_str().ok());
            assert_eq!(agent, Some(concat!("monkeytrading-engine/", env!("CARGO_PKG_VERSION"))));
            axum::Json(serde_json::json!([]))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let candles = Candles::new(&format!("http://{addr}")).unwrap();
    let rows = candles.fetch_with("BTC-USD", 60, 1_792_489_740_000, 1_792_489_800_000, None, || Ok(())).await.unwrap();
    assert!(rows.is_empty());
}

fn fixed(text: &str) -> Fixed {
    text.parse().unwrap()
}

/// One slow page fetch cannot stall the caller's own deadline, even when its body stalls between chunks for longer
/// than the caller's service interval. While the body arrives slowly, `between` runs on chunk progress and on the
/// interval.
#[tokio::test]
async fn fetch_with_services_the_caller_while_the_body_trickles() {
    let app = axum::Router::new().route(
        "/products/BTC-USD/candles",
        axum::routing::get(|| async move {
            let chunks: Vec<&'static [u8]> =
                vec![br#"[ [1792489800,"2370.1","2380.5","2375.2","2378.9","12.5"]"#.as_slice(), b"]"];
            let body = futures_util::stream::unfold((chunks, 0usize), |(chunks, n)| async move {
                if n == 1 {
                    // A single request stalls mid-body, past the caller's service interval.
                    tokio::time::sleep(Duration::from_millis(400)).await;
                }
                if n >= chunks.len() {
                    None
                } else {
                    Some((Ok::<&'static [u8], std::convert::Infallible>(chunks[n]), (chunks, n + 1)))
                }
            });
            axum::body::Body::from_stream(body)
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let candles = Candles::new(&format!("http://{addr}")).unwrap();
    let mut services = 0u32;
    let rows = candles
        .fetch_with("BTC-USD", 60, 1_792_489_740_000, 1_792_489_800_000, Some(Duration::from_millis(25)), || {
            services += 1;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert!(services >= 8, "serviced {services} times across a 400ms stall at a 25ms interval, not only per chunk");
}

/// The service flushes at the one-second deadline and holds the buffer before it.
#[tokio::test]
async fn service_live_holds_the_flush_deadline() {
    let dir = scratch_dir("backfill-service-live");
    let mut store = Store::open_in(&dir, Retentions::defaults(), [0x42; 32]).unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel(QUEUE);
    let mut live = Live { flushed_at: tokio::time::Instant::now() - FLUSH_EVERY, ..Live::new(rx) };
    tx.send(Report::Sample((1, 1_792_489_800_000, fixed("67000")))).await.unwrap();
    service_live(&mut live, &mut store).unwrap();
    assert!(live.buffered.is_empty(), "a due deadline flushes");
    let reader = store.reader();
    let page = reader.page(1, Resolution::S1, i64::MIN, i64::MAX, 100, 100).await.unwrap();
    assert!(page.entries.iter().any(|entry| entry.close == fixed("67000")));

    let (tx, rx) = tokio::sync::mpsc::channel(QUEUE);
    let mut live = Live::new(rx);
    tx.send(Report::Sample((1, 1_792_489_800_000, fixed("67100")))).await.unwrap();
    service_live(&mut live, &mut store).unwrap();
    assert_eq!(live.buffered.len(), 1, "before the deadline the buffer holds the sample");
}

/// A write that the cache rejects is marked as the cache's own. The run loop therefore stops the node rather than
/// retry a backfill under a run key whose aborted rows the host may have read.
#[tokio::test]
async fn a_cache_write_failure_in_the_shared_service_is_marked_as_the_caches_own() {
    let dir = scratch_dir("backfill-store-fault");
    let mut store = Store::open_in(&dir, Retentions::defaults(), [0x42; 32]).unwrap();
    rusqlite::Connection::open(dir.join("marks.sqlite")).unwrap().execute("CREATE TABLE host_note (x)", []).unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel(QUEUE);
    let mut live = Live { flushed_at: tokio::time::Instant::now() - FLUSH_EVERY, ..Live::new(rx) };
    tx.send(Report::Sample((1, 1_792_489_800_000, fixed("67000")))).await.unwrap();
    let err = service_live(&mut live, &mut store).expect_err("a changed schema refuses the write");
    assert!(err.downcast_ref::<StoreFault>().is_some(), "{err:#}");
}

/// A seed that the cache rejects comes back from `seed_market` marked as the cache's own, and the run loop turns it
/// into a stopped task.
#[tokio::test]
async fn a_rejected_seed_is_marked_as_the_caches_own() {
    let app = axum::Router::new()
        .route("/products/BTC-USD/candles", axum::routing::get(|| async move { axum::Json(serde_json::json!([])) }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let cfg = BackfillSection {
        enabled: true,
        base_url: format!("http://{addr}"),
        depth_1m: Duration::from_secs(60),
        depth_1h: Duration::ZERO,
        depth_1d: Duration::ZERO,
        massive: None,
        alpaca: None,
    };
    let candles = Providers::new(&cfg, Keys::default()).unwrap();
    let dir = scratch_dir("backfill-rejected-seed");
    let mut store = Store::open_in(&dir, Retentions::defaults(), [0x42; 32]).unwrap();
    rusqlite::Connection::open(dir.join("marks.sqlite")).unwrap().execute("CREATE TABLE host_note (x)", []).unwrap();
    let (_tx, rx) = tokio::sync::mpsc::channel(QUEUE);
    let mut live = Live::new(rx);
    let source = Source::coinbase("BTC-USD");
    let err =
        seed_market(&candles, &source, 1, (&cfg, &Listing::always_open()), 1_792_489_800_000, &mut store, &mut live)
            .await
            .expect_err("a changed schema refuses the seed");
    assert!(err.downcast_ref::<StoreFault>().is_some(), "{err:#}");
}

/// Runs end to end over `seed_market`. A queued live mark reaches the cache across a backfill's slow pages, with the
/// flush deadline already due. A quiet market's newest mark must reach the cache in the same way.
#[tokio::test]
async fn seed_market_services_live_marks_across_its_pages() {
    let app = axum::Router::new().route(
        "/products/BTC-USD/candles",
        axum::routing::get(|| async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            axum::Json(serde_json::json!([]))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let cfg = BackfillSection {
        enabled: true,
        base_url: format!("http://{addr}"),
        depth_1m: Duration::from_secs(60),
        depth_1h: Duration::ZERO,
        depth_1d: Duration::ZERO,
        massive: None,
        alpaca: None,
    };
    let candles = Providers::new(&cfg, Keys::default()).unwrap();
    let mut store = Store::open_in(&scratch_dir("backfill-service-seed"), Retentions::defaults(), [0x42; 32]).unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel(QUEUE);
    let mut live = Live { flushed_at: tokio::time::Instant::now() - FLUSH_EVERY, ..Live::new(rx) };
    tx.send(Report::Sample((1, 1_792_489_800_000, fixed("67000")))).await.unwrap();
    drop(tx);
    seed_market(
        &candles,
        &Source::coinbase("BTC-USD"),
        1,
        (&cfg, &Listing::always_open()),
        1_792_489_800_000,
        &mut store,
        &mut live,
    )
    .await
    .unwrap();
    assert!(live.buffered.is_empty(), "the queued sample drained across the backfill");
    let reader = store.reader();
    let page = reader.page(1, Resolution::S1, i64::MIN, i64::MAX, 100, 100).await.unwrap();
    assert!(page.entries.iter().any(|entry| entry.close == fixed("67000")), "the live mark reached the cache");
}
