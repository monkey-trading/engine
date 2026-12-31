//! These tests read a stretch before the oldest bucket that a cache holds from a vendor stand-in. The stretch reaches
//! the bucket just below the oldest one held. They also check which answers with no bars fail a market.

use std::sync::{Arc, Mutex};

use super::vendor_tests::{DAY, HOUR, MINUTE, NOW, Seen, aggs, buckets, config, fixed, keys, serve, source, vendor};
use super::{Kind, Listing, Providers, seed_market};
use crate::config::Venue;
use crate::history::marks::run::Live;
use crate::history::marks::store::Store;
use crate::history::marks::{Resolution, Retentions};
use crate::test_support::scratch_dir;

/// A stretch before a cache's oldest bucket is requested up to the end of that bucket's predecessor. The bucket just
/// below the oldest held one is therefore whole, and nothing already held is requested again.
#[tokio::test]
async fn a_stretch_before_the_oldest_bucket_held_reaches_the_bucket_just_below_it() {
    let (seen, base) = (Seen::default(), Arc::new(Mutex::new(String::new())));
    let url = serve(aggs(seen.clone(), base.clone())).await;
    *base.lock().unwrap() = url.clone();
    let cfg = config(Some(vendor(&url)), None);
    let providers = Providers::new(&cfg, keys()).unwrap();
    let mut store = Store::open_in(&scratch_dir("vendor-stretch-before"), Retentions::defaults(), [0x42; 32]).unwrap();
    let price = fixed("1.08");
    let seed = |resolution: Resolution, ts: i64| crate::history::marks::store::Seed {
        market: 10,
        resolution,
        ts,
        open: price,
        high: price,
        low: price,
        close: price,
    };
    // The cache holds the minutes from five before `NOW` to `NOW`, and every hour and day that the depths ask for.
    let oldest = NOW - NOW.rem_euclid(MINUTE) - 5 * MINUTE;
    let mut held: Vec<_> = buckets(oldest, NOW, MINUTE).map(|ts| seed(Resolution::M1, ts)).collect();
    held.extend(buckets(NOW - 3 * HOUR, NOW, HOUR).map(|ts| seed(Resolution::H1, ts)));
    held.extend(buckets(NOW - 2 * DAY, NOW, DAY).map(|ts| seed(Resolution::D1, ts)));
    store.seed(&held, NOW).unwrap();
    let (_tx, rx) = tokio::sync::mpsc::channel(crate::history::marks::run::QUEUE);
    let mut live = Live::new(rx);
    let src = source(Venue::Massive, "EUR-USD", Kind::Forex);
    let listing = Listing::always_open();
    let seeded = seed_market(&providers, &src, 10, (&cfg, &listing), NOW, &mut store, &mut live).await.unwrap();
    // Ten minutes of depth less the five held leaves the five minutes before the oldest. The last of them is the
    // bucket just below the oldest.
    assert_eq!(seeded, 5, "the minutes from NOW less ten to the one below the oldest held");
    let page = store.reader().page(10, Resolution::M1, i64::MIN, i64::MAX, 100, 100).await.unwrap();
    let times: Vec<i64> = page.entries.iter().map(|entry| entry.ts).collect();
    assert!(times.contains(&(oldest - MINUTE)), "the bucket just below the oldest held is whole: {times:?}");
    let asked: Vec<_> = seen.lock().unwrap().iter().map(|(path, ..)| path.clone()).collect();
    assert!(asked.iter().all(|path| path.contains("/minute/")), "only minutes were lacking: {asked:?}");
    assert!(
        asked.iter().all(|path| path.ends_with(&format!("/{}", oldest - 1))),
        "the window ends at the bucket below: {asked:?}"
    );
}

/// Serves a vendor stand-in with no bars.
async fn empty_vendor() -> String {
    let app = axum::Router::new().route(
        "/v2/aggs/ticker/{ticker}/range/{multiplier}/{span}/{from}/{to}",
        axum::routing::get(|| async { axum::Json(serde_json::json!({"status": "OK", "resultsCount": 0})) }),
    );
    serve(app).await
}

/// A market of live marks that no provider has seeded counts as a first fetch. An answer with no bars therefore fails
/// it. An empty cache's fetch fails in the same way. A market that a provider has seeded before may have a stretch
/// with no bars, in a closure.
#[tokio::test]
async fn an_answer_with_no_bars_fails_only_a_market_no_provider_has_seeded() {
    let url = empty_vendor().await;
    let cfg = config(Some(vendor(&url)), None);
    let providers = Providers::new(&cfg, keys()).unwrap();
    let src = source(Venue::Massive, "EUR-USD", Kind::Forex);
    let (_tx, rx) = tokio::sync::mpsc::channel(crate::history::marks::run::QUEUE);
    let mut live = Live::new(rx);
    let price = fixed("1.08");

    let mut store = Store::open_in(&scratch_dir("vendor-live-only"), Retentions::defaults(), [0x42; 32]).unwrap();
    store.observe(&[(10, NOW - 5 * MINUTE, price), (10, NOW, price)]).unwrap();
    let err = seed_market(&providers, &src, 10, (&cfg, &Listing::always_open()), NOW, &mut store, &mut live)
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("returned no bars"), "{err:#}");

    // The cache holds seeded daily and hourly history, one seeded minute ten minutes before `NOW`, and a live mark
    // twenty-five minutes before `NOW`. The minutes since the seeded minute are a stretch with no bars.
    let mut store = Store::open_in(&scratch_dir("vendor-seeded"), Retentions::defaults(), [0x42; 32]).unwrap();
    let seed = |resolution: Resolution, ts: i64| crate::history::marks::store::Seed {
        market: 10,
        resolution,
        ts,
        open: price,
        high: price,
        low: price,
        close: price,
    };
    let mut held: Vec<_> = buckets(NOW - 2 * DAY, NOW, DAY).map(|ts| seed(Resolution::D1, ts)).collect();
    held.extend(buckets(NOW - 3 * HOUR, NOW, HOUR).map(|ts| seed(Resolution::H1, ts)));
    held.extend(buckets(NOW - 10 * MINUTE, NOW - 30 * MINUTE + 20 * MINUTE, MINUTE).map(|ts| seed(Resolution::M1, ts)));
    store.seed(&held, NOW).unwrap();
    store.observe(&[(10, NOW - 25 * MINUTE, price)]).unwrap();
    let listing = Listing::always_open();
    assert_eq!(seed_market(&providers, &src, 10, (&cfg, &listing), NOW, &mut store, &mut live).await.unwrap(), 0);
}

/// An older stretch of hours reaches the hour just below the oldest one held, and the vendor answers that hour whole.
#[tokio::test]
async fn an_older_stretch_of_hours_reaches_the_hour_just_below_the_oldest_held() {
    let (seen, base) = (Seen::default(), Arc::new(Mutex::new(String::new())));
    let url = serve(aggs(seen.clone(), base.clone())).await;
    *base.lock().unwrap() = url.clone();
    let cfg = config(Some(vendor(&url)), None);
    let providers = Providers::new(&cfg, keys()).unwrap();
    let mut store = Store::open_in(&scratch_dir("vendor-hours-below"), Retentions::defaults(), [0x42; 32]).unwrap();
    let price = fixed("1.08");
    let seed = |resolution: Resolution, ts: i64| crate::history::marks::store::Seed {
        market: 10,
        resolution,
        ts,
        open: price,
        high: price,
        low: price,
        close: price,
    };
    let oldest_hour = Resolution::H1.bucket(NOW - HOUR);
    let mut held: Vec<_> = buckets(NOW - 10 * MINUTE, NOW, MINUTE).map(|ts| seed(Resolution::M1, ts)).collect();
    held.extend(buckets(oldest_hour, NOW, HOUR).map(|ts| seed(Resolution::H1, ts)));
    held.extend(buckets(NOW - 2 * DAY, NOW, DAY).map(|ts| seed(Resolution::D1, ts)));
    store.seed(&held, NOW).unwrap();
    let (_tx, rx) = tokio::sync::mpsc::channel(crate::history::marks::run::QUEUE);
    let mut live = Live::new(rx);
    let src = source(Venue::Massive, "EUR-USD", Kind::Forex);
    seed_market(&providers, &src, 10, (&cfg, &Listing::always_open()), NOW, &mut store, &mut live).await.unwrap();
    let hours = store.reader().page(10, Resolution::H1, i64::MIN, i64::MAX, 100, 100).await.unwrap();
    assert!(hours.entries.iter().any(|e| e.ts == oldest_hour - HOUR), "the hour just below the oldest held is there");
    let asked: Vec<_> = seen.lock().unwrap().iter().map(|(path, ..)| path.clone()).collect();
    let hour_asks: Vec<_> = asked.iter().filter(|path| path.contains("/hour/")).collect();
    assert!(hour_asks.iter().all(|path| path.ends_with(&format!("/{}", oldest_hour - 1))), "{hour_asks:?}");
}
