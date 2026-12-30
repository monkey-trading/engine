//! What a backfill asks for of a cache that holds some of it: the ranges each resolution lacks, and a start fetching
//! only those.

use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use engine_core::types::Millis;

use super::gaps::{Held, Span, lacking, merged, plan};
use super::{Keys, Listing, Providers, Source, seed_market};
use crate::history::marks::follow::tests::{NOW, backfill, recording_server};
use crate::history::marks::run::{Live, QUEUE};
use crate::history::marks::store::{Seed, Store};
use crate::history::marks::{Resolution, Retentions};
use crate::test_support::scratch_dir;

const MIN: Millis = 60_000;

/// What a cache lacks of a resolution's depth: all of it with nothing held, nothing when it reaches the depth and the
/// present, else the stretch past its newest bucket or the one before its oldest.
#[test]
fn a_backfill_requests_only_the_stretches_the_cache_lacks() {
    let (now, depth) = (NOW, 600 * MIN);
    let held = |oldest, newest| Some(Span { oldest, newest, seeded: true });
    let m1 = |held: Option<Span>| lacking(held.as_ref(), Resolution::M1, depth, (now, false));

    let whole = m1(None);
    assert_eq!((whole.ranges, whole.expects_bars), (vec![(now - depth, now)], true));
    // It reaches the depth and the present, or the bucket before it.
    assert!(m1(held(now - depth, now)).ranges.is_empty());
    assert!(m1(held(now - depth + MIN, now - MIN)).ranges.is_empty());
    // A gap since its newest bucket: only the stretch after it, from the next bucket.
    assert_eq!(m1(held(now - depth, now - 30 * MIN)).ranges, [(now - 29 * MIN, now)]);
    // A depth the cache does not reach back to: only the stretch before its oldest bucket.
    assert_eq!(m1(held(now - 100 * MIN, now)).ranges, [(now - depth, now - 101 * MIN)]);
    // Both at once, the newest stretch first.
    assert_eq!(
        m1(held(now - 100 * MIN, now - 30 * MIN)).ranges,
        [(now - 29 * MIN, now), (now - depth, now - 101 * MIN)]
    );
    // A cache whose newest bucket is older than the depth lacks the whole of it, not more.
    let stale = m1(held(now - 2 * depth, now - depth - 5 * MIN));
    assert_eq!((stale.ranges, stale.expects_bars), (vec![(now - depth, now)], true));
    // A gap is a first fetch, so bars are expected of it, only in a market no series of which a provider seeded; the
    // 1m series alone loses its seeded buckets to the log's marks and the retention, so one never decides it.
    let live = Some(Span { oldest: now - 50 * MIN, newest: now, seeded: false });
    assert!(lacking(live.as_ref(), Resolution::M1, depth, (now, true)).expects_bars);
    assert!(!m1(held(now - 50 * MIN, now - 30 * MIN)).expects_bars);
}

/// A plan names each resolution's ranges, leaves out one that lacks nothing and holds a depth to the retention.
#[test]
fn a_plan_leaves_out_a_resolution_that_lacks_nothing_and_asks_no_further_back_than_a_retention_keeps() {
    let now = NOW;
    let depths = [
        (Resolution::M1, Duration::from_secs(600)),
        (Resolution::H1, Duration::from_secs(3 * 3_600)),
        (Resolution::D1, Duration::ZERO),
    ];
    let held = Held::from([(Resolution::M1, Span { oldest: now - 600_000, newest: now, seeded: true })]);
    let planned = plan(&held, &depths, None, now).unwrap();
    let resolutions: Vec<_> = planned.iter().map(|lacking| lacking.resolution).collect();
    assert_eq!(resolutions, [Resolution::H1, Resolution::D1], "the 1m cache lacks nothing");

    let keeps = Retentions { s1: 0, m1: 100 * MIN, h1: 3_600_000, d1: None };
    let held = Held::from([(Resolution::M1, Span { oldest: now - 100 * MIN, newest: now, seeded: true })]);
    let deep = [(Resolution::M1, Duration::from_secs(600 * 60))];
    assert!(plan(&held, &deep, Some(keeps), now).unwrap().is_empty(), "a depth past its retention asks for no more");
}

#[test]
fn ranges_that_overlap_or_touch_join() {
    assert_eq!(merged(vec![(50, 60), (10, 20), (20, 30), (70, 80), (55, 65)]), [(10, 30), (50, 65), (70, 80)]);
}

/// A start's backfill requests only what its own cache lacks: with the minutes up to a gap held, the stretch since.
#[tokio::test]
async fn a_start_fetches_only_what_its_cache_lacks() {
    let asked = Arc::<Mutex<Vec<(i64, i64, i64)>>>::default();
    let mut cfg = backfill(recording_server(Arc::new(AtomicUsize::new(0)), asked.clone()).await);
    (cfg.depth_1h, cfg.depth_1d) = (Duration::from_secs(3_600), Duration::from_secs(86_400));
    let mut store = Store::open_in(&scratch_dir("backfill-held"), Retentions::defaults(), [0x42; 32]).unwrap();
    let price: engine_core::Fixed = "67000".parse().unwrap();
    let seed = |resolution: Resolution, ts: i64| Seed {
        market: 1,
        resolution,
        ts,
        open: price,
        high: price,
        low: price,
        close: price,
    };
    // The minutes from ten before NOW to three before it, and the hour and the day back to their depths.
    let rows: Vec<_> = (NOW - 600_000..=NOW - 180_000)
        .step_by(60_000)
        .map(|ts| seed(Resolution::M1, ts))
        .chain([Resolution::H1, Resolution::D1].into_iter().flat_map(|resolution| {
            let depth = if resolution == Resolution::H1 { 3_600_000 } else { 86_400_000 };
            [resolution.bucket(NOW - depth), resolution.bucket(NOW)].map(|ts| seed(resolution, ts))
        }))
        .collect();
    store.seed(&rows, NOW).unwrap();
    let (_tx, rx) = tokio::sync::mpsc::channel(QUEUE);
    let mut live = Live::new(rx);
    let providers = Providers::new(&cfg, Keys::default()).unwrap();
    let seeded = seed_market(
        &providers,
        &Source::coinbase("BTC-USD"),
        1,
        (&cfg, &Listing::always_open()),
        NOW,
        &mut store,
        &mut live,
    )
    .await
    .unwrap();
    // The three minutes from the one after its newest to NOW, and nothing at the hour or the day.
    assert_eq!(seeded, 3);
    assert_eq!(*asked.lock().unwrap(), [(60, NOW - 120_000, NOW)]);
}
