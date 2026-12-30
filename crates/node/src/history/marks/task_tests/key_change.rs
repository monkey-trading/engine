//! This test checks that a start under a new marks key drops the prior cache's rows. The start also drops the backfill
//! marker of each market whose rows it drops. The task therefore fetches those markets' provider history again,
//! rather than trusting a marker for history that is gone. A market that held no rows keeps its marker.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::{priced_node, prices};
use crate::clock::Clock;
use crate::config::{BackfillSection, Venue};
use crate::history::marks::Retentions;
use crate::history::marks::backfill::Source;
use crate::history::marks::run;
use crate::history::marks::store::Store;
use crate::test_support::scratch_dir;

#[tokio::test]
async fn a_start_under_a_new_marks_key_backfills_again() {
    // A candles stand-in that counts the requests it answers.
    let asked = Arc::new(AtomicUsize::new(0));
    let counter = asked.clone();
    let candles = move || {
        counter.fetch_add(1, Ordering::SeqCst);
        async move { axum::Json(serde_json::json!([])) }
    };
    let app = axum::Router::new().route("/products/BTC-USD/candles", axum::routing::get(candles));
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

    let dir = scratch_dir("marks-key-change");
    let (node, clock) = priced_node(&dir);
    node.submit(prices(1, clock.now_ms(), "67000")).await;

    // The prior run, under another marks key, had backfilled market 1 at the coverage that this run asks for.
    let prior = scratch_dir("marks-key-change-prior");
    let mut earlier = Store::open_in(&prior, Retentions::defaults(), [0x43; 32]).unwrap();
    earlier.observe(&[(1, clock.now_ms(), "67000".parse().unwrap())]).unwrap();
    let coverage = run::coverage(cfg.depths(Venue::Coinbase).unwrap(), Retentions::defaults()).unwrap();
    earlier.mark_backfilled(1, "coinbase", "BTC-USD", clock.now_ms(), coverage).unwrap();
    drop(earlier);

    let cache = scratch_dir("marks-key-change-cache");
    let mut store = Store::open_in(&cache, Retentions::defaults(), [0x42; 32]).unwrap();
    assert_eq!(store.import_prior(&prior.join("marks.sqlite")).unwrap(), 0, "a row verified under another key");
    assert!(store.backfilled().unwrap().is_empty(), "a backfill marker outlived its rows");

    let (_samples, rx) = tokio::sync::mpsc::channel(run::QUEUE);
    let live = run::Live::new(rx);
    let sources = BTreeMap::from([(1, Source::coinbase("BTC-USD"))]);
    let task = tokio::spawn(run::run(
        store,
        node.tx.downgrade(),
        Some(cfg),
        (sources, Default::default()),
        live,
        Default::default(),
    ));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    while asked.load(Ordering::SeqCst) == 0 {
        assert!(tokio::time::Instant::now() < deadline, "the provider was never asked for market 1's history");
        assert!(!task.is_finished(), "the marks task ended before it backfilled");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    task.abort();
    node.stop().await;
}
