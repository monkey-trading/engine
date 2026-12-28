//! These tests check a futures market's roll-adjusted history, the aggregation of bars into buckets, and the choice
//! of a market's provider. They run against the stand-ins' shapes in `vendor_tests`.

use std::collections::BTreeMap;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::get;
use engine_core::session::Schedule;
use serde_json::{Value, json};

use super::plan::aggregate;
use super::roll::Roll;
use super::vendor_tests::{DAY, HOUR, MINUTE, NOW, Seen, buckets, config, fixed, keys, serve, source, step_of, vendor};
use super::{Keys, Kind, Listing, Providers, Source, fetch_market, resolve, seed_market, sources};
use crate::config::Venue;
use crate::history::marks::run::Live;
use crate::history::marks::store::Store;
use crate::history::marks::{Provenance, Resolution, Retentions};
use crate::test_support::scratch_dir;

/// Serves a Massive futures stand-in. ESH7 trades 10 below ESM7. ESM7 spikes at 15:45, which is `roll_at` plus
/// fifteen minutes. ESH7 spikes after the roll, once ESM7 holds the index. Minutes in `closed` have no bar.
fn futures_app(seen: Seen, roll_at: i64, closed: Option<(i64, i64)>) -> axum::Router {
    let minute_value = move |ticker: &str, t: i64| -> i64 {
        let idx = (t - roll_at) / MINUTE;
        match ticker {
            "ESH7" => 50_000 + idx + if t == roll_at + 20 * MINUTE { 5_000 } else { 0 },
            _ => 50_010 + idx + if t == roll_at + 15 * MINUTE { 100 } else { 0 },
        }
    };
    axum::Router::new()
        .route(
            "/futures/v1/aggs/{ticker}",
            get(
                move |State(seen): State<Seen>,
                      Path(ticker): Path<String>,
                      Query(query): Query<BTreeMap<String, String>>,
                      headers: HeaderMap| async move {
                    seen.lock().unwrap().push((ticker.clone(), query.clone(), headers));
                    let step = step_of(&query["resolution"]);
                    let (from, to): (i64, i64) = (
                        query["window_start.gte"].parse::<i64>().unwrap() / 1_000_000,
                        query["window_start.lt"].parse::<i64>().unwrap() / 1_000_000,
                    );
                    let results: Vec<Value> = buckets(from, to - 1, step)
                        .filter(|t| closed.is_none_or(|(from, to)| !(from..to).contains(t)))
                        .map(|t| {
                            let p = minute_value(&ticker, t);
                            json!({"window_start": t * 1_000_000, "open": p, "high": p, "low": p, "close": p})
                        })
                        .collect();
                    Json(json!({"results": results, "status": "OK"}))
                },
            ),
        )
        .with_state(seen)
}

/// The history of a futures market follows its rolls. It uses each contract's minute bars for the time that the
/// contract held the index, shifted to the engine's adjustment. The cache serves the history as seeded.
#[tokio::test]
async fn futures_history_follows_the_roll_and_is_labelled_seeded() {
    // The roll is at 15:30.
    let roll_at = NOW - 110 * MINUTE;
    let seen = Seen::default();
    let app = futures_app(seen.clone(), roll_at, None);
    let url = serve(app).await;
    let mut section = vendor(&url);
    (section.depth_1m, section.depth_1h) = (Duration::from_secs(2 * 3_600), Duration::from_secs(4 * 3_600));
    let cfg = config(Some(section), None);
    let providers = Providers::new(&cfg, keys()).unwrap();
    let roll = Roll {
        contracts: vec![("ESH7".into(), 0), ("ESM7".into(), roll_at)],
        front: "ESM7".into(),
        adjustment: fixed("2"),
    };
    let listing = Listing { roll: Some(roll), hours: Schedule::AlwaysOpen, underlying: None };
    let src = source(Venue::Massive, "ESM7", Kind::Futures);
    let mut store = Store::open_in(&scratch_dir("vendor-futures"), Retentions::defaults(), [0x42; 32]).unwrap();
    let (_tx, rx) = tokio::sync::mpsc::channel(8);
    let mut live = Live::new(rx);
    assert!(seed_market(&providers, &src, 20, (&cfg, &listing), NOW, &mut store, &mut live).await.unwrap() > 0);

    let reader = store.reader();
    let minutes = reader.page(20, Resolution::M1, i64::MIN, i64::MAX, 1000, 1000).await.unwrap();
    let close_at = |ts: i64| minutes.entries.iter().find(|e| e.ts == ts).map(|e| e.close).unwrap();
    // After the roll, the close is ESM7's own price plus the adjustment. Before the roll, it is ESH7's price plus the
    // adjustment less the gap of -10.
    assert_eq!(
        close_at(NOW - 5 * MINUTE),
        fixed("50010") + fixed(&((NOW - 5 * MINUTE - roll_at) / MINUTE).to_string()) + fixed("2")
    );
    assert_eq!(close_at(roll_at - MINUTE), fixed("50000") - fixed("1") + fixed("2") + fixed("10"));

    // The hour that holds the roll is built from ESH7's half hour and ESM7's half hour of minute bars, including the
    // spike.
    let hours = reader.page(20, Resolution::H1, i64::MIN, i64::MAX, 1000, 1000).await.unwrap();
    let hour = hours.entries.iter().find(|e| e.ts == roll_at - 30 * MINUTE).expect("the hour of the roll");
    assert_eq!(
        hour.open,
        fixed("50000") - fixed("30") + fixed("2") + fixed("10"),
        "opens on ESH7 at the top of the hour"
    );
    assert_eq!(
        hour.high,
        fixed("50010") + fixed("15") + fixed("100") + fixed("2"),
        "the incoming contract's spike is in the hour"
    );
    assert!(hour.high < fixed("51000"), "ESH7's spike after the roll is not in the hour");
    assert_eq!(hour.close, fixed("50010") + fixed("29") + fixed("2"), "closes on ESM7");
    assert!(minutes.entries.iter().chain(&hours.entries).all(|e| e.provenance == Provenance::SeededFromProvider));

    let seen = seen.lock().unwrap();
    assert!(seen.iter().all(|(_, _, h)| h.get("authorization").unwrap() == "Bearer massive-test-key"));
    let gap_asks = seen
        .iter()
        .filter(|(_, q, _)| q["resolution"] == "1min" && q["window_start.lt"] == (roll_at * 1_000_000).to_string())
        .map(|(t, ..)| t.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        gap_asks,
        ["ESH7", "ESM7"].into(),
        "the gap is measured on minute bars of both contracts before the roll"
    );
}

/// A roll at a reopening has no bar in the hours before it, so its gap is measured before the closure.
#[tokio::test]
async fn a_roll_at_a_reopening_measures_its_gap_before_the_closure() {
    let roll_at = NOW - 110 * MINUTE;
    let app = futures_app(Seen::default(), roll_at, Some((roll_at - 3 * HOUR, roll_at)));
    let url = serve(app).await;
    let mut section = vendor(&url);
    section.depth_1m = Duration::from_secs(6 * 3_600);
    let cfg = config(Some(section), None);
    let providers = Providers::new(&cfg, keys()).unwrap();
    let roll = Roll {
        contracts: vec![("ESH7".into(), 0), ("ESM7".into(), roll_at)],
        front: "ESM7".into(),
        adjustment: fixed("2"),
    };
    let listing = Listing { roll: Some(roll), hours: Schedule::AlwaysOpen, underlying: None };
    let src = source(Venue::Massive, "ESM7", Kind::Futures);
    let rows = fetch_market(&providers, &src, 20, (&cfg, &listing), NOW).await.unwrap();
    let before = rows.iter().find(|r| r.resolution == Resolution::M1 && r.ts == roll_at - 4 * HOUR).unwrap();
    assert_eq!(before.close, fixed("50000") - fixed("240") + fixed("2") + fixed("10"), "shifted by the gap of -10");
}

/// A knock-out market, which no feed quotes, backfills from its underlying's source and listing.
#[test]
fn a_knock_out_market_backfills_from_its_underlying() {
    let sources = BTreeMap::from([(1, Source::coinbase("BTC-USD"))]);
    let underlying = Listing::always_open();
    let knock_out = Listing { underlying: Some(1), ..Listing::always_open() };
    let listings = BTreeMap::from([(1, underlying), (41, knock_out), (50, Listing::always_open())]);
    let resolved = |market| resolve(&sources, &listings, market).map(|(source, _)| source.symbol.clone());
    assert_eq!(resolved(1).as_deref(), Some("BTC-USD"));
    assert_eq!(resolved(41).as_deref(), Some("BTC-USD"), "the knock-out follows BTC-USD");
    assert_eq!(resolved(50), None, "a market with no source and no underlying has none");
}

#[tokio::test]
async fn a_futures_market_with_no_listing_fails_cleanly() {
    let cfg = config(Some(vendor("http://127.0.0.1:1")), None);
    let providers = Providers::new(&cfg, keys()).unwrap();
    let err = fetch_market(
        &providers,
        &source(Venue::Massive, "ESM7", Kind::Futures),
        20,
        (&cfg, &Listing::always_open()),
        NOW,
    )
    .await
    .unwrap_err();
    assert!(format!("{err:#}").contains("listing is unknown"), "{err:#}");
}

#[test]
fn hours_build_a_utc_day_from_first_open_to_last_close() {
    let hour = |ts: i64, o: &str, h: &str, l: &str, c: &str| super::Candle {
        ts,
        open: fixed(o),
        high: fixed(h),
        low: fixed(l),
        close: fixed(c),
    };
    let seeds = aggregate(
        7,
        Resolution::D1,
        3 * DAY,
        vec![
            hour(DAY, "10", "12", "9", "11"),
            hour(DAY + HOUR, "11", "15", "10", "14"),
            hour(2 * DAY, "14", "14", "13", "13"),
        ],
    );
    let days: Vec<_> = seeds.iter().map(|s| (s.ts, s.open, s.high, s.low, s.close)).collect();
    assert_eq!(
        days,
        [
            (DAY, fixed("10"), fixed("15"), fixed("9"), fixed("14")),
            (2 * DAY, fixed("14"), fixed("14"), fixed("13"), fixed("13")),
        ]
    );
    assert!(aggregate(7, Resolution::D1, DAY, vec![hour(2 * DAY, "1", "1", "1", "1")]).is_empty(), "past now");
}

/// A share falls to Alpaca where Alpaca's key is held, and to Massive's stock bars where it is not. Crypto stays with
/// Coinbase, and a vendor with no section or key maps nothing.
#[test]
fn a_share_takes_alpaca_while_its_key_is_held_and_massive_otherwise() {
    use crate::config::{
        FeedProvider, FeedsSection, KeyPairSection, SecretName, VenueConnection, VenueSymbol, VenuesSection,
    };
    let secret = |name: &str| SecretName::try_from(name.to_owned()).unwrap();
    let conn = |venue, url: &str, market, symbol: &str| VenueConnection {
        venue,
        url: url.to_owned(),
        api_key_env: None,
        api_key_secret: None,
        oauth: None,
        key_pair: (venue == Venue::Alpaca).then(|| KeyPairSection {
            key_id_env: None,
            secret_key_env: None,
            key_id_secret: Some(secret("alpaca_key_id")),
            secret_key_secret: Some(secret("alpaca_secret_key")),
        }),
        warm: None,
        stamp_margin: None,
        symbols: vec![VenueSymbol { market, symbol: symbol.to_owned(), contract: None }],
    };
    let feeds = FeedsSection {
        provider: FeedProvider::Venues,
        interval: Duration::from_millis(250),
        mock_mids: Vec::new(),
        venues: Some(VenuesSection {
            quoted_from: None,
            timeout: Duration::from_secs(10),
            reconnect_min: Duration::from_millis(500),
            reconnect_max: Duration::from_secs(30),
            stale_after: Duration::from_secs(1),
            min_quote_spacing: Duration::from_millis(10),
            ping_interval: Duration::from_secs(1),
            max_delay: Duration::from_secs(2),
            connections: vec![
                conn(Venue::Coinbase, "wss://advanced-trade-ws.coinbase.com", 1, "BTC-USD"),
                conn(Venue::Massive, "wss://socket.massive.com/forex", 10, "EUR-USD"),
                conn(Venue::Massive, "wss://socket.massive.com/futures", 20, "ESZ6"),
                conn(Venue::Massive, "wss://socket.massive.com/stocks", 40, "AAPL"),
                conn(Venue::Alpaca, "wss://stream.data.alpaca.markets/v2/sip", 40, "AAPL"),
                conn(Venue::Kraken, "wss://ws.kraken.com/v2", 1, "BTC/USD"),
            ],
        }),
    };
    let both = config(Some(vendor("https://api.massive.com")), Some(vendor("https://data.alpaca.markets")));
    let venue_of = |mapped: &BTreeMap<u32, Source>, market: u32| mapped.get(&market).map(|s| (s.venue, s.kind));

    let mapped = sources(&feeds, &both, &keys());
    assert_eq!(venue_of(&mapped, 1), Some((Venue::Coinbase, Kind::Crypto)));
    assert_eq!(venue_of(&mapped, 10), Some((Venue::Massive, Kind::Forex)));
    assert_eq!(venue_of(&mapped, 20), Some((Venue::Massive, Kind::Futures)));
    assert_eq!(venue_of(&mapped, 40), Some((Venue::Alpaca, Kind::Stock)), "Alpaca serves a share it quotes");

    let no_alpaca_key = Keys { alpaca: None, ..keys() };
    assert_eq!(venue_of(&sources(&feeds, &both, &no_alpaca_key), 40), Some((Venue::Massive, Kind::Stock)));
    let no_alpaca_section = config(both.massive.clone(), None);
    assert_eq!(venue_of(&sources(&feeds, &no_alpaca_section, &keys()), 40), Some((Venue::Massive, Kind::Stock)));

    let nothing = sources(&feeds, &config(None, None), &Keys::default());
    assert_eq!(nothing.keys().copied().collect::<Vec<_>>(), [1], "only Coinbase's crypto needs no key");
}

/// A stretch before the cache's oldest bucket that ends before a later roll is shifted by the adjustment less that
/// roll's gap. A fetch to the present shifts it in the same way. The stretch is not shifted by the current adjustment.
#[tokio::test]
async fn a_stretch_before_a_later_roll_is_shifted_by_the_rolls_after_it() {
    let roll_at = NOW - 50 * MINUTE;
    let url = serve(futures_app(Seen::default(), roll_at, None)).await;
    let mut section = vendor(&url);
    section.depth_1m = Duration::from_secs(6 * 3_600);
    let cfg = config(Some(section), None);
    let providers = Providers::new(&cfg, keys()).unwrap();
    let roll = Roll {
        contracts: vec![("ESH7".into(), 0), ("ESM7".into(), roll_at)],
        front: "ESM7".into(),
        adjustment: fixed("2"),
    };
    let listing = Listing { roll: Some(roll), hours: Schedule::AlwaysOpen, underlying: None };
    let src = source(Venue::Massive, "ESM7", Kind::Futures);
    let mut store = Store::open_in(&scratch_dir("vendor-futures-before"), Retentions::defaults(), [0x42; 32]).unwrap();
    let price = fixed("50000");
    let seed = |resolution: Resolution, ts: i64| crate::history::marks::store::Seed {
        market: 20,
        resolution,
        ts,
        open: price,
        high: price,
        low: price,
        close: price,
    };
    // The cache holds the minutes from an hour before the roll to `NOW`, and the hours and days that the depths ask
    // for.
    let oldest = roll_at - HOUR;
    let mut held: Vec<_> = buckets(oldest, NOW, MINUTE).map(|ts| seed(Resolution::M1, ts)).collect();
    let oldest_hour = Resolution::H1.bucket(NOW - 60 * MINUTE);
    held.extend(buckets(oldest_hour, NOW, HOUR).map(|ts| seed(Resolution::H1, ts)));
    held.extend(buckets(NOW - 2 * DAY, NOW, DAY).map(|ts| seed(Resolution::D1, ts)));
    store.seed(&held, NOW).unwrap();
    let (_tx, rx) = tokio::sync::mpsc::channel(8);
    let mut live = Live::new(rx);
    assert!(seed_market(&providers, &src, 20, (&cfg, &listing), NOW, &mut store, &mut live).await.unwrap() > 0);
    let minutes = store.reader().page(20, Resolution::M1, i64::MIN, i64::MAX, 1000, 1000).await.unwrap();
    let close_at = |ts: i64| minutes.entries.iter().find(|e| e.ts == ts).map(|e| e.close).unwrap();
    // ESH7's close four hours before the roll is its price less 240 minutes of drift, shifted in the same way as a
    // fetch to `NOW` shifts it.
    assert_eq!(close_at(roll_at - 4 * HOUR), fixed("50000") - fixed("240") + fixed("2") + fixed("10"));
    // The bucket just below the oldest held is whole.
    assert!(minutes.entries.iter().any(|e| e.ts == oldest - MINUTE));
    // The hour just below the oldest held hour is built from its sixty minutes, not from its first minute. ESH7 drifts
    // by one unit a minute, so the hour opens at its first minute's price and closes at its last minute's price.
    let hours = store.reader().page(20, Resolution::H1, i64::MIN, i64::MAX, 1000, 1000).await.unwrap();
    let below = hours.entries.iter().find(|e| e.ts == oldest_hour - HOUR).expect("the hour just below the oldest held");
    let at =
        |minute: i64| fixed(&(50_000 + (oldest_hour - HOUR + minute * MINUTE - roll_at) / MINUTE + 12).to_string());
    assert_eq!((below.open, below.close), (at(0), at(59)));
}
