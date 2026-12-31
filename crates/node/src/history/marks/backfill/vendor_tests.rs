//! These tests run Massive's and Alpaca's bars against loopback stand-ins. They cover the key that each request
//! carries, paging, the market's trading hours, and a plan's rate limit.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use engine_core::Fixed;
use engine_core::session::Schedule;
use serde_json::{Value, json};

use super::{Keys, Kind, Listing, Providers, Source, fetch_market, seed_market};
use crate::config::{ApiKey, BackfillSection, VendorBackfill, Venue};
use crate::history::marks::run::Live;
use crate::history::marks::store::Store;
use crate::history::marks::{Resolution, Retentions};
use crate::test_support::scratch_dir;

/// The engine's time in the stand-ins' data, a Thursday at 17:20 UTC, which is on no hour boundary.
pub(super) const NOW: i64 = 1_797_528_000_000;
pub(super) const MINUTE: i64 = 60_000;
pub(super) const HOUR: i64 = 3_600_000;
pub(super) const DAY: i64 = 24 * HOUR;

pub(super) fn fixed(text: &str) -> Fixed {
    text.parse().unwrap()
}

/// The requests that a stand-in saw, each with its path, query and headers.
pub(super) type Seen = Arc<Mutex<Vec<(String, BTreeMap<String, String>, HeaderMap)>>>;

pub(super) async fn serve(app: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// Returns a vendor section with ten minutes of 1m, three hours of 1h and two days of 1d. Its rate is 60,000 requests a
/// minute, which keeps the starts of two requests at least 1 millisecond apart.
pub(super) fn vendor(base_url: &str) -> VendorBackfill {
    VendorBackfill {
        base_url: base_url.to_owned(),
        requests_per_minute: 60_000,
        depth_1m: Duration::from_secs(600),
        depth_1h: Duration::from_secs(3 * 3_600),
        depth_1d: Duration::from_secs(2 * 86_400),
    }
}

pub(super) fn config(massive: Option<VendorBackfill>, alpaca: Option<VendorBackfill>) -> BackfillSection {
    BackfillSection {
        enabled: true,
        base_url: "https://api.exchange.coinbase.com".to_owned(),
        depth_1m: Duration::from_secs(60),
        depth_1h: Duration::from_secs(60),
        depth_1d: Duration::from_secs(60),
        massive,
        alpaca,
    }
}

pub(super) fn keys() -> Keys {
    Keys {
        massive: Some(ApiKey::obtained("massive-test-key".into())),
        alpaca: Some((ApiKey::obtained("alpaca-test-id".into()), ApiKey::obtained("alpaca-test-secret".into()))),
    }
}

pub(super) fn source(venue: Venue, symbol: &str, kind: Kind) -> Source {
    Source { venue, symbol: symbol.to_owned(), kind }
}

/// Returns the bucket starts of width `step`, from the start of the bucket that holds `from` through `to`.
pub(super) fn buckets(from: i64, to: i64, step: i64) -> impl Iterator<Item = i64> {
    let first = from - from.rem_euclid(step);
    (0..).map(move |n| first + n * step).take_while(move |t| *t <= to)
}

pub(super) fn step_of(span: &str) -> i64 {
    match span {
        "minute" | "1min" | "1Min" => MINUTE,
        "hour" | "1hour" | "1Hour" => HOUR,
        _ => DAY,
    }
}

/// Returns a router that answers Massive's custom bars, with every bucket in the window at the prices that the `bar`
/// closure gives. When the request is the first of a minute series, the answer gives a second page's address in
/// `next_url`.
pub(super) fn aggs(seen: Seen, base: Arc<Mutex<String>>) -> axum::Router {
    let handler = |State((seen, base)): State<(Seen, Arc<Mutex<String>>)>,
                   Path(p): Path<Vec<String>>,
                   Query(q): Query<BTreeMap<String, String>>,
                   h: HeaderMap| async move {
        seen.lock().unwrap().push((p.join("/"), q.clone(), h));
        let (step, from, to): (i64, i64, i64) = (step_of(&p[2]), p[3].parse().unwrap(), p[4].parse().unwrap());
        let bar = |t: i64| json!({"t": t, "o": 100 + t / MINUTE % 7, "h": 120, "l": 90, "c": 100 + t / MINUTE % 7});
        let mut times: Vec<i64> = buckets(from, to, step).collect();
        if p[2] == "minute" && !q.contains_key("cursor") {
            let rest = times.split_off(times.len() / 2);
            let next =
                format!("{}/v2/aggs/ticker/{}/range/1/minute/{}/{}?cursor=2", base.lock().unwrap(), p[0], rest[0], to);
            return Json(json!({"results": times.into_iter().map(bar).collect::<Vec<_>>(), "next_url": next}));
        }
        if q.get("cursor").is_some_and(|c| c == "2") {
            let rest: Vec<i64> = buckets(from, to, step).collect();
            return Json(json!({"results": rest.into_iter().map(bar).collect::<Vec<_>>()}));
        }
        Json(json!({"results": times.into_iter().map(bar).collect::<Vec<_>>()}))
    };
    axum::Router::new()
        .route("/v2/aggs/ticker/{ticker}/range/{multiplier}/{span}/{from}/{to}", get(handler))
        .with_state((seen, base))
}

/// A forex pair's bars are requested as `C:EURUSD`, under the Massive key as a bearer token. The client follows the
/// second page of a series, whose address `next_url` gives.
#[tokio::test]
async fn massive_forex_bars_page_under_the_connections_key() {
    let (seen, base) = (Seen::default(), Arc::new(Mutex::new(String::new())));
    let url = serve(aggs(seen.clone(), base.clone())).await;
    *base.lock().unwrap() = url.clone();
    let cfg = config(Some(vendor(&url)), None);
    let providers = Providers::new(&cfg, keys()).unwrap();
    let rows = fetch_market(
        &providers,
        &source(Venue::Massive, "EUR-USD", Kind::Forex),
        10,
        (&cfg, &Listing::always_open()),
        NOW,
    )
    .await
    .unwrap();
    let minutes: Vec<i64> = rows.iter().filter(|r| r.resolution == Resolution::M1).map(|r| r.ts).collect();
    assert_eq!(
        minutes,
        (0..10).map(|n| NOW - 10 * MINUTE + n * MINUTE).collect::<Vec<_>>(),
        "both pages' minutes, once each"
    );
    for resolution in [Resolution::H1, Resolution::D1] {
        assert!(rows.iter().any(|r| r.resolution == resolution), "{resolution:?} is seeded too");
    }
    assert!(rows.iter().all(|r| r.market == 10));
    let seen = seen.lock().unwrap();
    assert!(
        seen.iter().all(|(path, ..)| path.starts_with("C:EURUSD/")),
        "{:?}",
        seen.iter().map(|s| &s.0).collect::<Vec<_>>()
    );
    assert!(
        seen.iter()
            .all(|(_, q, h)| h.get("authorization").unwrap() == "Bearer massive-test-key" && !q.contains_key("apiKey"))
    );
    assert!(
        seen.iter()
            .filter(|(_, q, _)| !q.contains_key("cursor"))
            .all(|(_, q, _)| q.get("adjusted").map(String::as_str) == Some("false")),
        "bars are as the market priced"
    );
    assert!(seen.iter().any(|(_, q, _)| q.contains_key("cursor")), "the next page was followed");
}

/// A `next_url` on another host is never requested, so the key stays with the vendor.
#[tokio::test]
async fn a_next_url_off_the_vendors_origin_is_refused() {
    let app = axum::Router::new().route(
        "/v2/aggs/ticker/{ticker}/range/{multiplier}/{span}/{from}/{to}",
        get(|| async { Json(json!({"results": [], "next_url": "http://203.0.113.9:1/v2/aggs/x"})) }),
    );
    let url = serve(app).await;
    let cfg = config(Some(vendor(&url)), None);
    let providers = Providers::new(&cfg, keys()).unwrap();
    let err = fetch_market(
        &providers,
        &source(Venue::Massive, "AAPL", Kind::Stock),
        40,
        (&cfg, &Listing::always_open()),
        NOW,
    )
    .await
    .unwrap_err();
    assert!(format!("{err:#}").contains("not on the vendor's origin"), "{err:#}");
}

/// A plan's 429 fails the market with an error that states the limit, and leaves the cache untouched.
#[tokio::test]
async fn a_rate_limited_vendor_fails_the_fetch_and_seeds_nothing() {
    let app = axum::Router::new().route(
        "/v2/aggs/ticker/{ticker}/range/{multiplier}/{span}/{from}/{to}",
        get(|| async { (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "12")], "slow down") }),
    );
    let url = serve(app).await;
    let cfg = config(Some(vendor(&url)), None);
    let providers = Providers::new(&cfg, keys()).unwrap();
    let mut store = Store::open_in(&scratch_dir("vendor-429"), Retentions::defaults(), [0x42; 32]).unwrap();
    let (_tx, rx) = tokio::sync::mpsc::channel(8);
    let mut live = Live::new(rx);
    let (src, listing) = (source(Venue::Massive, "EUR-USD", Kind::Forex), Listing::always_open());
    let err = seed_market(&providers, &src, 10, (&cfg, &listing), NOW, &mut store, &mut live).await.unwrap_err();
    assert!(format!("{err:#}").contains("rate limit") && format!("{err:#}").contains("retry-after 12"), "{err:#}");
    let page = store.reader().page(10, Resolution::M1, i64::MIN, i64::MAX, 100, 100).await.unwrap();
    assert!(page.entries.is_empty());
}

/// An answer with no bars for the deepest series of an empty cache's fetch fails the market. The run loop therefore
/// writes no marker for the market, and tries it again.
#[tokio::test]
async fn an_answer_with_no_bars_fails_the_market() {
    let app = axum::Router::new().route(
        "/v2/aggs/ticker/{ticker}/range/{multiplier}/{span}/{from}/{to}",
        get(|| async { Json(json!({"status": "OK", "resultsCount": 0})) }),
    );
    let url = serve(app).await;
    let cfg = config(Some(vendor(&url)), None);
    let providers = Providers::new(&cfg, keys()).unwrap();
    let err = fetch_market(
        &providers,
        &source(Venue::Massive, "EUR-USD", Kind::Forex),
        10,
        (&cfg, &Listing::always_open()),
        NOW,
    )
    .await
    .unwrap_err();
    assert!(format!("{err:#}").contains("returned no bars"), "{err:#}");
}

/// The requests wait out the plan's rate. At 600 a minute, the starts of two requests are at least 100 ms apart. The
/// fetch makes at least four requests, so it takes at least 100 ms for each request after the first.
#[tokio::test]
async fn requests_are_paced_to_the_plans_rate() {
    let (seen, base) = (Seen::default(), Arc::new(Mutex::new(String::new())));
    let url = serve(aggs(seen.clone(), base.clone())).await;
    *base.lock().unwrap() = url.clone();
    let mut section = vendor(&url);
    section.requests_per_minute = 600;
    let cfg = config(Some(section), None);
    let providers = Providers::new(&cfg, keys()).unwrap();
    let started = tokio::time::Instant::now();
    fetch_market(&providers, &source(Venue::Massive, "EUR-USD", Kind::Forex), 10, (&cfg, &Listing::always_open()), NOW)
        .await
        .unwrap();
    let requests = seen.lock().unwrap().len() as u32;
    assert!(requests >= 4, "{requests} requests");
    assert!(
        started.elapsed() >= Duration::from_millis(100) * (requests - 1),
        "{requests} requests took {:?}",
        started.elapsed()
    );
}

/// A response that is slow to start does not stall the marks task, which is serviced while the request waits.
#[tokio::test]
async fn the_live_queue_is_serviced_while_a_vendor_request_is_outstanding() {
    let app = axum::Router::new().route(
        "/v2/aggs/ticker/{ticker}/range/{multiplier}/{span}/{from}/{to}",
        get(|| async {
            tokio::time::sleep(Duration::from_millis(400)).await;
            Json(json!({"results": []}))
        }),
    );
    let url = serve(app).await;
    let cfg = config(Some(vendor(&url)), None);
    let providers = Providers::new(&cfg, keys()).unwrap();
    let vendor = providers.massive.as_ref().unwrap();
    let mut services = 0u32;
    let url = reqwest::Url::parse(&format!("{url}/v2/aggs/ticker/AAPL/range/1/minute/0/1")).unwrap();
    vendor
        .get(&url, "AAPL", || {
            services += 1;
            Ok(())
        })
        .await
        .unwrap();
    assert!(services >= 8, "serviced {services} times across a 400ms wait for headers at a 25ms interval");
}

/// A response that never starts fails at the request deadline. A market fetched as a good page and then a page past
/// the byte limit seeds nothing. The failure leaves the cache as it was, and leaves the market to retry.
#[tokio::test]
async fn a_stalled_or_oversized_page_fails_the_market_and_seeds_nothing() {
    let base = Arc::new(Mutex::new(String::new()));
    let app = axum::Router::new()
        .route(
            "/v2/aggs/ticker/{ticker}/range/{multiplier}/{span}/{from}/{to}",
            get(|State(base): State<Arc<Mutex<String>>>, Path(p): Path<Vec<String>>, Query(q): Query<BTreeMap<String, String>>| async move {
                match (p[0].as_str(), q.get("cursor")) {
                    ("C:SLOW", _) => {
                        tokio::time::sleep(Duration::from_secs(5)).await;
                        Json(json!({"results": []}))
                    }
                    (_, None) => {
                        let next = format!("{}/v2/aggs/ticker/{}/range/1/minute/0/1?cursor=2", base.lock().unwrap(), p[0]);
                        Json(json!({"results": [{"t": NOW - MINUTE, "o": 1, "h": 1, "l": 1, "c": 1}], "next_url": next}))
                    }
                    _ => Json(json!({"results": [], "padding": "x".repeat(2 << 20)})),
                }
            }),
        )
        .with_state(base.clone());
    let url = serve(app).await;
    *base.lock().unwrap() = url.clone();
    let cfg = config(Some(vendor(&url)), None);
    let providers = Providers::new(&cfg, keys()).unwrap();
    let mut store = Store::open_in(&scratch_dir("vendor-bounds"), Retentions::defaults(), [0x42; 32]).unwrap();
    let (_tx, rx) = tokio::sync::mpsc::channel(8);
    let mut live = Live::new(rx);
    let listing = Listing::always_open();

    let started = tokio::time::Instant::now();
    let slow = source(Venue::Massive, "SLOW", Kind::Forex);
    let err = seed_market(&providers, &slow, 10, (&cfg, &listing), NOW, &mut store, &mut live).await.unwrap_err();
    assert!(format!("{err:#}").contains("fetching"), "{err:#}");
    assert!(started.elapsed() < Duration::from_secs(4), "the request deadline held: {:?}", started.elapsed());

    let big = source(Venue::Massive, "EUR-USD", Kind::Forex);
    let err = seed_market(&providers, &big, 11, (&cfg, &listing), NOW, &mut store, &mut live).await.unwrap_err();
    assert!(format!("{err:#}").contains("exceeds"), "{err:#}");
    for market in [10, 11] {
        let page = store.reader().page(market, Resolution::M1, i64::MIN, i64::MAX, 100, 100).await.unwrap();
        assert!(page.entries.is_empty(), "market {market} was seeded from a failed fetch");
    }
}

/// A series that falls wholly in a closure is left out. A pair's day is built from its hours inside the market's
/// hours. Only the deepest series decides whether the provider answered.
#[tokio::test]
async fn a_closure_leaves_a_shorter_series_empty_and_a_days_out_of_hours_prices_out_of_the_day() {
    let app = axum::Router::new().route(
        "/v2/aggs/ticker/{ticker}/range/{multiplier}/{span}/{from}/{to}",
        get(|Path(p): Path<Vec<String>>| async move {
            let (step, from, to): (i64, i64, i64) = (step_of(&p[2]), p[3].parse().unwrap(), p[4].parse().unwrap());
            // The market closes at 16:00 UTC, which is `NOW` less 80 minutes, and a provider price after the close
            // spikes.
            let bar = |t: i64| json!({"t": t, "o": 100, "h": if t >= NOW - 80 * MINUTE { 999 } else { 101 }, "l": 99, "c": 100});
            Json(json!({"results": buckets(from, to, step).map(bar).collect::<Vec<_>>()}))
        }),
    );
    let url = serve(app).await;
    let mut section = vendor(&url);
    section.depth_1m = Duration::from_secs(3_600);
    let cfg = config(Some(section), None);
    let hours: Schedule = serde_json::from_value(json!({
        "kind": "weekly", "tz": "UTC", "windows": [{"open": "Thu 00:00", "close": "Thu 16:00"}], "closed_dates": []
    }))
    .unwrap();
    let listing = Listing { roll: None, hours, underlying: None };
    let providers = Providers::new(&cfg, keys()).unwrap();
    let rows = fetch_market(&providers, &source(Venue::Massive, "EUR-USD", Kind::Forex), 10, (&cfg, &listing), NOW)
        .await
        .unwrap();
    assert!(rows.iter().all(|r| r.resolution != Resolution::M1), "the last hour is a closure, so no minute is seeded");
    let day = rows.iter().find(|r| r.resolution == Resolution::D1 && r.ts == NOW - 17 * HOUR - 20 * MINUTE).unwrap();
    assert_eq!(day.high, fixed("101"), "the spike after the close is not in the day");
}

/// Alpaca's bars are requested from the SIP feed under the key pair's headers. The client follows
/// `next_page_token`. The backfill builds every series of a share from minute bars.
#[tokio::test]
async fn alpaca_bars_ask_for_sip_under_the_key_pair_and_page() {
    let seen = Seen::default();
    let app = axum::Router::new()
        .route(
            "/v2/stocks/{symbol}/bars",
            get(
                |State(seen): State<Seen>,
                 Path(symbol): Path<String>,
                 Query(query): Query<BTreeMap<String, String>>,
                 headers: HeaderMap| async move {
                    seen.lock().unwrap().push((symbol, query.clone(), headers));
                    let at = |t: i64| {
                        chrono::DateTime::from_timestamp_millis(t)
                            .unwrap()
                            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                    };
                    let parse = |text: &str| chrono::DateTime::parse_from_rfc3339(text).unwrap().timestamp_millis();
                    let (from, to) = (parse(&query["start"]), parse(&query["end"]));
                    let mut times: Vec<i64> = buckets(from, to, MINUTE).collect();
                    let next = match query.get("page_token") {
                        None if times.len() > 4 => {
                            let rest = times.split_off(times.len() / 2);
                            Some((rest, "p2"))
                        }
                        _ => None,
                    };
                    let bar = |t: i64| json!({"t": at(t), "o": 250, "h": 251, "l": 249, "c": 250.5});
                    match (query.get("page_token"), next) {
                        (None, Some((_, token))) => Json(
                            json!({"bars": times.into_iter().map(bar).collect::<Vec<_>>(), "next_page_token": token}),
                        ),
                        (Some(_), _) => {
                            let rest: Vec<i64> = buckets(from + (to - from) / 2, to, MINUTE).collect();
                            Json(
                                json!({"bars": rest.into_iter().map(bar).collect::<Vec<_>>(), "next_page_token": null}),
                            )
                        }
                        _ => Json(
                            json!({"bars": times.into_iter().map(bar).collect::<Vec<_>>(), "next_page_token": null}),
                        ),
                    }
                },
            ),
        )
        .with_state(seen.clone());
    let url = serve(app).await;
    let cfg = config(None, Some(vendor(&url)));
    let providers = Providers::new(&cfg, keys()).unwrap();
    let rows =
        fetch_market(&providers, &source(Venue::Alpaca, "AAPL", Kind::Stock), 40, (&cfg, &Listing::always_open()), NOW)
            .await
            .unwrap();
    for resolution in [Resolution::M1, Resolution::H1, Resolution::D1] {
        assert!(rows.iter().any(|r| r.resolution == resolution), "{resolution:?} is seeded from minute bars");
    }
    let day = rows.iter().find(|r| r.resolution == Resolution::D1).unwrap();
    assert_eq!((day.high, day.low), (fixed("251"), fixed("249")));
    let seen = seen.lock().unwrap();
    assert!(seen.iter().all(|(symbol, q, h)| symbol == "AAPL"
        && q.get("feed").map(String::as_str) == Some("sip")
        && q.get("adjustment").map(String::as_str) == Some("raw")
        && q.get("timeframe").map(String::as_str) == Some("1Min")
        && h.get("apca-api-key-id").unwrap() == "alpaca-test-id"
        && h.get("apca-api-secret-key").unwrap() == "alpaca-test-secret"
        && !q.keys().any(|k| k.to_lowercase().contains("key"))));
    assert!(
        seen.iter().any(|(_, q, _)| q.get("page_token").map(String::as_str) == Some("p2")),
        "the next page was followed"
    );
}

/// A bar outside the market's trading hours is not history of its index, so a share's pre-market minutes are not
/// seeded.
#[tokio::test]
async fn bars_outside_the_markets_hours_are_not_seeded() {
    let app = axum::Router::new().route(
        "/v2/stocks/{symbol}/bars",
        get(|Query(q): Query<BTreeMap<String, String>>| async move {
            let parse = |text: &str| chrono::DateTime::parse_from_rfc3339(text).unwrap().timestamp_millis();
            let bars: Vec<Value> = buckets(parse(&q["start"]), parse(&q["end"]), MINUTE)
                .map(|t| {
                    let at = chrono::DateTime::from_timestamp_millis(t)
                        .unwrap()
                        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                    json!({"t": at, "o": 250, "h": 251, "l": 249, "c": 250})
                })
                .collect();
            Json(json!({"bars": bars, "next_page_token": null}))
        }),
    );
    let url = serve(app).await;
    let mut section = vendor(&url);
    section.depth_1m = Duration::from_secs(3 * 3_600);
    let cfg = config(None, Some(section));
    // `NOW` is a Thursday at 17:20 UTC, and the market is open from 16:00 to 17:00 UTC only.
    let hours: Schedule = serde_json::from_value(json!({
        "kind": "weekly", "tz": "UTC", "windows": [{"open": "Thu 16:00", "close": "Thu 17:00"}], "closed_dates": []
    }))
    .unwrap();
    let listing = Listing { roll: None, hours, underlying: None };
    let providers = Providers::new(&cfg, keys()).unwrap();
    let rows =
        fetch_market(&providers, &source(Venue::Alpaca, "AAPL", Kind::Stock), 40, (&cfg, &listing), NOW).await.unwrap();
    let minutes: Vec<i64> = rows.iter().filter(|r| r.resolution == Resolution::M1).map(|r| r.ts).collect();
    let open = NOW - 80 * MINUTE;
    assert_eq!(minutes.first(), Some(&open), "the first seeded minute is the session's open");
    assert!(minutes.iter().all(|t| (open..open + 60 * MINUTE).contains(t)), "{minutes:?}");
    assert_eq!(minutes.len(), 60);
}
