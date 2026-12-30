//! These tests check that a vendor's pagination cursor of the wrong type fails the fetch. They also check the path
//! that a share takes through Massive's stock bars.

use std::collections::BTreeMap;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::routing::get;
use engine_core::session::Schedule;
use serde_json::{Value, json};

use super::vendor_tests::{MINUTE, NOW, Seen, buckets, config, fixed, keys, serve, source, vendor};
use super::{Kind, Listing, Providers, fetch_market};
use crate::config::Venue;
use crate::history::marks::Resolution;

/// A cursor that is neither absent, null nor text fails the fetch for each vendor, and the error identifies the cursor.
/// The market is therefore retried, and no completion marker is written. A page with no bars and such a cursor does
/// not end the pages either.
#[tokio::test]
async fn a_cursor_of_the_wrong_type_fails_the_fetch_for_each_vendor() {
    let massive = axum::Router::new().route(
        "/v2/aggs/ticker/{ticker}/range/{multiplier}/{span}/{from}/{to}",
        get(|| async { Json(json!({"results": [], "next_url": 5})) }),
    );
    let alpaca = axum::Router::new()
        .route("/v2/stocks/{symbol}/bars", get(|| async { Json(json!({"bars": null, "next_page_token": 7})) }));
    for (venue, kind, symbol, app, cursor) in [
        (Venue::Massive, Kind::Stock, "AAPL", massive, "next_url"),
        (Venue::Alpaca, Kind::Stock, "AAPL", alpaca, "next_page_token"),
    ] {
        let url = serve(app).await;
        let cfg =
            if venue == Venue::Massive { config(Some(vendor(&url)), None) } else { config(None, Some(vendor(&url))) };
        let providers = Providers::new(&cfg, keys()).unwrap();
        let error = fetch_market(&providers, &source(venue, symbol, kind), 40, (&cfg, &Listing::always_open()), NOW)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains(&format!("the page's {cursor} is")), "{venue:?}: {error:#}");
    }
}

/// A share that `sources` maps to Massive's stock bars is requested as minute bars under its plain ticker, with no
/// forex prefix. `sources` maps a share to Massive's stock bars when Alpaca's backfill does not serve it. The mapping
/// also needs Massive's backfill section, Massive's key and a Massive stocks connection that quotes the share. The
/// share's 1m, 1h and 1d seeds are built from the minute bars inside the market's hours.
#[tokio::test]
async fn massive_stock_bars_are_minute_bars_under_the_plain_ticker_and_seed_every_series() {
    let seen = Seen::default();
    let app = axum::Router::new()
        .route(
            "/v2/aggs/ticker/{ticker}/range/{multiplier}/{span}/{from}/{to}",
            get(
                |State(seen): State<Seen>,
                 Path(p): Path<Vec<String>>,
                 Query(q): Query<BTreeMap<String, String>>,
                 h: axum::http::HeaderMap| async move {
                    seen.lock().unwrap().push((p.join("/"), q, h));
                    let (from, to): (i64, i64) = (p[3].parse().unwrap(), p[4].parse().unwrap());
                    let bars: Vec<Value> = buckets(from, to, MINUTE)
                        .map(|t| json!({"t": t, "o": 250, "h": 251, "l": 249, "c": 250}))
                        .collect();
                    Json(json!({"results": bars}))
                },
            ),
        )
        .with_state(seen.clone());
    let url = serve(app).await;
    let mut section = vendor(&url);
    section.depth_1m = Duration::from_secs(3 * 3_600);
    let cfg = config(Some(section), None);
    // `NOW` is a Thursday at 17:20 UTC, and the market is open from 16:00 to 17:00 UTC only.
    let hours: Schedule = serde_json::from_value(json!({
        "kind": "weekly", "tz": "UTC", "windows": [{"open": "Thu 16:00", "close": "Thu 17:00"}], "closed_dates": []
    }))
    .unwrap();
    let listing = Listing { roll: None, hours, underlying: None };
    let providers = Providers::new(&cfg, keys()).unwrap();
    let rows = fetch_market(&providers, &source(Venue::Massive, "AAPL", Kind::Stock), 40, (&cfg, &listing), NOW)
        .await
        .unwrap();
    let paths: Vec<String> = seen.lock().unwrap().iter().map(|(path, ..)| path.clone()).collect();
    assert!(!paths.is_empty());
    assert!(paths.iter().all(|path| path.starts_with("AAPL/1/minute/")), "{paths:?}");
    let open = NOW - 80 * MINUTE;
    let minutes: Vec<i64> = rows.iter().filter(|r| r.resolution == Resolution::M1).map(|r| r.ts).collect();
    assert!(minutes.iter().all(|t| (open..open + 60 * MINUTE).contains(t)), "{minutes:?}");
    assert_eq!(minutes.len(), 60);
    for resolution in [Resolution::H1, Resolution::D1] {
        let seeds: Vec<_> = rows.iter().filter(|r| r.resolution == resolution).collect();
        assert!(!seeds.is_empty(), "{resolution:?} is seeded from the minute bars");
        assert!(seeds.iter().all(|r| (r.high, r.low) == (fixed("251"), fixed("249"))), "{resolution:?}");
    }
}
