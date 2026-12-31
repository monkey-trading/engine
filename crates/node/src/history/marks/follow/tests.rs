//! These tests check a following member's provider backfill. The history is fetched while the member follows, and
//! seeded with its folded marks once its node starts. The member's first
//! answer holds the depth where the staged rows and the imported rows together cover it.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{Done, Following, Staged};
use crate::config::{BackfillSection, Venue};
use crate::history::marks::backfill::{Keys, Listing, Providers, Source};
use crate::history::marks::fold::MarkFold;
use crate::history::marks::run::coverage;
use crate::history::marks::store::{MARKS_FILE, Seed, Store};
use crate::history::marks::{Resolution, Retentions};
use crate::test_support::{scratch_dir, wait_for};
use engine_core::types::MarketId;

/// The engine time from which the tests fetch back, on a minute boundary.
pub(crate) const NOW: i64 = 1_792_489_800_000;

/// Serves a loopback candles endpoint and returns its base URL. The endpoint answers `BTC-USD` with one candle for
/// each bucket in the window asked, newest first, and counts each request in `hits`.
pub(crate) async fn candles_server(hits: Arc<AtomicUsize>) -> String {
    recording_server(hits, Arc::default()).await
}

/// Serves the same endpoint as `candles_server`, and records each request as its granularity in seconds and its
/// window in milliseconds.
pub(crate) async fn recording_server(hits: Arc<AtomicUsize>, asked: Arc<Mutex<Vec<(i64, i64, i64)>>>) -> String {
    let app = axum::Router::new().route(
        "/products/BTC-USD/candles",
        axum::routing::get(move |query: axum::extract::Query<BTreeMap<String, String>>| {
            let (hits, asked) = (hits.clone(), asked.clone());
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                let seconds = |key: &str| {
                    chrono::DateTime::parse_from_rfc3339(&query[key]).expect("an RFC 3339 window").timestamp()
                };
                let step: i64 = query["granularity"].parse().unwrap();
                let (start, end) = (seconds("start"), seconds("end"));
                asked.lock().unwrap().push((step, start * 1_000, end * 1_000));
                let rows: Vec<_> = (0..=(end - start) / step)
                    .rev()
                    .map(|i| serde_json::json!([start + i * step, "67000", "67010", "67005", "67008", "1"]))
                    .collect();
                axum::Json(rows)
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// Returns the backfill that the tests ask for, with ten minutes of 1m candles and one candle at each other
/// resolution.
pub(crate) fn backfill(base_url: String) -> BackfillSection {
    BackfillSection {
        enabled: true,
        base_url,
        depth_1m: Duration::from_secs(600),
        depth_1h: Duration::ZERO,
        depth_1d: Duration::ZERO,
        massive: None,
        alpaca: None,
    }
}

/// The history that a member fetched while following reaches its cache with its folded marks. Once the catch-up has
/// run, the cache's first answer holds the whole depth and records the backfill as done. A member that fetched
/// nothing has an empty cache and a backfill still to run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_following_members_fetch_reaches_its_cache_at_its_first_answer() {
    let hits = Arc::new(AtomicUsize::new(0));
    let cfg = backfill(candles_server(hits.clone()).await);
    let retentions = Retentions::defaults();
    let covers = coverage(cfg.depths(Venue::Coinbase).unwrap(), retentions).unwrap();
    let source = Source::coinbase("BTC-USD");
    let following = Following::spawn(
        Providers::new(&cfg, Keys::default()).unwrap(),
        cfg,
        BTreeMap::from([(1, source)]),
        retentions,
        None,
    );
    following.list(vec![1], NOW, BTreeMap::from([(1, Listing::always_open())]));
    // There are three resolutions, each with one request or more, so the market is fetched whole.
    wait_for("the market's fetch", async {
        while hits.load(Ordering::SeqCst) < 3 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let staged = loop {
        let staged = following.shared.lock().unwrap().staged.done.len();
        if staged == 1 {
            break following.finish().await;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let mut fold = MarkFold::new(retentions);
    fold.stage(staged);

    let store = Store::open_in(&scratch_dir("follow-first-answer"), retentions, [0x42; 32]).unwrap();
    store.defer();
    let reader = store.reader();
    assert!(!reader.ready());
    let mut store = store;
    store.catch_up(None, Some(fold)).unwrap();
    assert!(reader.ready());
    let page = reader.page(1, Resolution::M1, i64::MIN, i64::MAX, 100, 100).await.unwrap();
    assert_eq!(page.entries.len(), 11, "ten minutes of 1m buckets, both ends");
    assert_eq!(page.entries.first().unwrap().ts, NOW - 600_000);
    assert_eq!(page.entries.last().unwrap().ts, NOW);
    assert_eq!(store.backfilled().unwrap().get(&1), Some(&covers), "the backfill is recorded, so none runs again");

    // A member that fetched nothing has no history and no marker.
    let mut bare = Store::open_in(&scratch_dir("follow-nothing"), retentions, [0x42; 32]).unwrap();
    bare.catch_up(None, Some(MarkFold::new(retentions))).unwrap();
    assert!(bare.backfilled().unwrap().is_empty());
    assert!(bare.reader().page(1, Resolution::M1, i64::MIN, i64::MAX, 100, 100).await.unwrap().entries.is_empty());
}

/// A fetch that the member stops part way, when it takes its turn or shuts down, stages no part of a market.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_market_the_member_stopped_part_way_stages_nothing() {
    let hits = Arc::new(AtomicUsize::new(0));
    let cfg = backfill(candles_server(hits.clone()).await);
    let retentions = Retentions::defaults();
    let source = Source::coinbase("BTC-USD");
    let following = Following::spawn(
        Providers::new(&cfg, Keys::default()).unwrap(),
        cfg,
        BTreeMap::from([(1, source)]),
        retentions,
        None,
    );
    following.list(vec![1], NOW, BTreeMap::from([(1, Listing::always_open())]));
    wait_for("the first request", async {
        while hits.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    let Staged { rows, done } = following.finish().await;
    assert!(rows.is_empty() && done.is_empty(), "{} rows staged from a market not finished", rows.len());
}

/// Builds a marks cache that holds market 1's candles as an earlier turn left them, and returns its file. The cache
/// holds one-minute buckets from `oldest` to `newest`, and the hour and the day of `NOW`.
fn cache_holding(name: &str, oldest: i64, newest: i64) -> std::path::PathBuf {
    let dir = scratch_dir(name);
    let mut store = Store::open_in(&dir, Retentions::defaults(), [0x42; 32]).unwrap();
    let seed = |resolution: Resolution, ts: i64| {
        let price: engine_core::Fixed = "67000".parse().unwrap();
        Seed { market: 1, resolution, ts, open: price, high: price, low: price, close: price }
    };
    let minutes = (oldest..=newest).step_by(60_000).map(|ts| seed(Resolution::M1, ts));
    let coarser = [Resolution::H1, Resolution::D1].map(|resolution| seed(resolution, resolution.bucket(NOW)));
    let rows: Vec<_> = minutes.chain(coarser).collect();
    store.seed(&rows, NOW).unwrap();
    dir.join(MARKS_FILE)
}

/// Returns what a following member fetched for markets 1 and 2, once both are done. Market 2 has no cache history.
/// The result holds the markets the member staged, the requests it made and the rows it staged for market 1.
async fn follow_with(cache: std::path::PathBuf) -> (Vec<MarketId>, Vec<(i64, i64, i64)>, Vec<Seed>) {
    let (hits, asked) = (Arc::new(AtomicUsize::new(0)), Arc::<Mutex<Vec<(i64, i64, i64)>>>::default());
    let cfg = backfill(recording_server(hits, asked.clone()).await);
    let sources = BTreeMap::from([(1, Source::coinbase("BTC-USD")), (2, Source::coinbase("BTC-USD"))]);
    let providers = Providers::new(&cfg, Keys::default()).unwrap();
    let following = Following::spawn(providers, cfg, sources, Retentions::defaults(), Some(cache));
    following.list(vec![1, 2], NOW, BTreeMap::from([(1, Listing::always_open()), (2, Listing::always_open())]));
    // Market 2 has nothing cached and is listed after market 1. When market 2's fetch completes, market 1 is therefore
    // settled.
    wait_for("the second market's fetch", async {
        while !following.shared.lock().unwrap().staged.done.iter().any(|done| done.market == 2) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let Staged { rows, done } = following.finish().await;
    let asked = asked.lock().unwrap().clone();
    (done.iter().map(|done| done.market).collect(), asked, rows.into_iter().filter(|row| row.market == 1).collect())
}

/// A member that returns to following with a cache that reaches the depth and the present fetches nothing for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_returning_with_a_full_cache_fetches_nothing_for_it() {
    let (staged, asked, rows) = follow_with(cache_holding("follow-full-cache", NOW - 600_000, NOW)).await;
    assert_eq!(staged, [2], "only the market with no cache is staged, and so marked complete");
    assert!(rows.is_empty(), "{} rows fetched for the full cache", rows.len());
    assert_eq!(asked.len(), 3, "market 2's three resolutions only: {asked:?}");
}

/// A member that returns after a gap fetches only the stretch since the cache's newest bucket.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_returning_after_a_gap_fetches_only_the_missing_stretch() {
    let (staged, asked, rows) = follow_with(cache_holding("follow-gap-cache", NOW - 900_000, NOW - 300_000)).await;
    assert_eq!(staged, [1, 2]);
    let mut fetched: Vec<_> = rows.iter().map(|row| (row.resolution, row.ts)).collect();
    fetched.sort();
    let expected: Vec<_> = (NOW - 240_000..=NOW).step_by(60_000).map(|ts| (Resolution::M1, ts)).collect();
    assert_eq!(fetched, expected, "the five buckets from the one after its newest to the present, and nothing older");
    assert!(asked.contains(&(60, NOW - 240_000, NOW)), "{asked:?}");
}

/// A market of which the follower fetched only a stretch is marked complete only if the cache it starts with holds
/// the rest.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_partial_fetch_is_marked_complete_only_over_a_cache_that_holds_the_rest() {
    let cfg = backfill("http://127.0.0.1:1".to_owned());
    let covers = coverage(cfg.depths(Venue::Coinbase).unwrap(), Retentions::defaults()).unwrap();
    let seed = |resolution: Resolution, ts: i64| {
        let price: engine_core::Fixed = "67000".parse().unwrap();
        Seed { market: 1, resolution, ts, open: price, high: price, low: price, close: price }
    };
    let staged = || Staged {
        rows: vec![seed(Resolution::M1, NOW)],
        done: vec![Done { market: 1, source: Source::coinbase("BTC-USD"), at: NOW, coverage: covers }],
    };
    let start = |name: &str, prior: Option<&std::path::Path>| {
        let mut fold = MarkFold::new(Retentions::defaults());
        fold.stage(staged());
        let mut store = Store::open_in(&scratch_dir(name), Retentions::defaults(), [0x42; 32]).unwrap();
        store.catch_up(prior, Some(fold)).unwrap();
        store
    };
    // An intact prior cache and the gap make up the depth. Without a prior cache, the gap alone does not.
    let prior = cache_holding("follow-prior-intact", NOW - 600_000, NOW - 60_000);
    assert_eq!(start("follow-prior-start", Some(&prior)).backfilled().unwrap().get(&1), Some(&covers));
    assert!(start("follow-no-prior", None).backfilled().unwrap().is_empty());
    // A prior cache written under another key loses its rows on import.
    let dir = scratch_dir("follow-prior-foreign");
    let mut foreign = Store::open_in(&dir, Retentions::defaults(), [0x43; 32]).unwrap();
    foreign.seed(&[seed(Resolution::M1, NOW - 60_000)], NOW).unwrap();
    drop(foreign);
    assert!(start("follow-foreign-start", Some(&dir.join(MARKS_FILE))).backfilled().unwrap().is_empty());
}

/// A prior cache of a schema other than this release's holds nothing that the follower may rely on, because the
/// start does not import it. The follower fetches every resolution of every market in full.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prior_cache_of_another_schema_is_fetched_over_in_full() {
    let cache = cache_holding("follow-other-schema", NOW - 600_000, NOW);
    rusqlite::Connection::open(&cache).unwrap().pragma_update(None, "user_version", 99).unwrap();
    let (staged, asked, rows) = follow_with(cache).await;
    assert_eq!(staged, [1, 2]);
    assert_eq!(asked.len(), 6, "three resolutions of each market: {asked:?}");
    assert_eq!(rows.iter().filter(|row| row.resolution == Resolution::M1).count(), 11, "the ten minutes, both ends");
}
