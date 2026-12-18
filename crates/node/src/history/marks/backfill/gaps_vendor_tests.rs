//! A stretch before the oldest bucket a cache holds, read from a vendor stand-in: it reaches the bucket just below.

use std::sync::{Arc, Mutex};

use super::vendor_tests::{DAY, HOUR, MINUTE, NOW, Seen, aggs, buckets, config, fixed, keys, serve, source, vendor};
use super::{Kind, Listing, Providers, seed_market};
use crate::config::Venue;
use crate::history::marks::run::Live;
use crate::history::marks::store::Store;
use crate::history::marks::{Resolution, Retentions};
use crate::test_support::scratch_dir;

/// A stretch before a cache's oldest bucket is asked for to the end of that bucket's predecessor, so the bucket just
/// below the oldest held one is whole, and nothing already held is asked for again.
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
    // The minutes from five before NOW to NOW are held, and every hour and day the depths ask for.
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
    // Ten minutes of depth less the five held: the five before the oldest, the last of them the bucket just below it.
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
