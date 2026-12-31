//! These tests cover the reads of the published histories, which run in turn, one read per venue at a time, on tasks
//! of their own. They check:
//!
//! - that reads that keep failing ahead of a suspect still leave it its turn;
//! - that a quote far outside the record is read ahead of a flood of quotes near its edge, and takes the place of one
//!   of them past the cap;
//! - that a venue's longest read finishes at its production pace while another venue is read beside it;
//! - that a read longer than a poll goes on across polls;
//! - that a history that would let a suspect go, under a class that the copy does not give it, waits for that class;
//! - that a check that would let a suspect go while the copy is unchecked is stored, and taken before any history;
//! - that a quote from a venue whose history the watcher cannot read counts as unchecked once, across a change of its
//!   class, and is never paged.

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

/// The number of pages of Massive's quotes that the stand-in serves.
const PAGES: usize = 15;

/// Serves Coinbase's stand-in, and returns its origin. The trades of a window that ends before `TS` plus 40 s fail to
/// read. A later window's trades are one trade at 100, 20 s past `TS`.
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

/// Serves Massive's stand-in, and returns its origin. It serves EUR-USD's quotes, one a page in `PAGES` pages, each a
/// mid of 1.0842 at `TS`.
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

/// Serves `app` on a loopback port, and returns its origin.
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
    // Four suspects whose windows' trades fail to read come ahead of one whose window's trades read.
    checker.suspects.extend((10..14).map(unread));
    let window = (TS - 10_000, TS + 50_000);
    checker.suspects.push(Suspect { ts: TS as u64 + 20_000, window_from: window.0, window_to: window.1, ..unread(14) });
    let fake = Fake::holding(&[]);
    let history =
        |checker: &Checker| checker.suspects.iter().find(|suspect| suspect.seq == 14).unwrap().progress.history.clone();
    // Each poll takes the read that the poll before started, and starts the next.
    for _ in 0..5 {
        poll_read(&mut checker, &fake).await;
    }
    assert_eq!(history(&checker), None, "one read of the venue at a time, each of the four ahead of it once");
    let failing = checker.suspects.iter().filter(|suspect| suspect.seq < 14);
    assert!(failing.clone().all(|suspect| suspect.progress.history.is_none()), "the others fail to read");
    assert!(failing.into_iter().all(|suspect| suspect.progress.history_tried_ms.is_some()), "each tried in turn");
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(history(&checker), Some(("100".into(), "100".into())), "its read, started fifth, taken");
}

/// Runs one poll, then waits for the reads that it started, so that the next poll takes them.
async fn poll_read(checker: &mut Checker, fake: &Fake) {
    poll(checker, fake, &[]).await;
    checker.reads_finished().await;
}

#[tokio::test]
async fn a_quote_far_outside_takes_a_near_ones_place_and_its_history_is_asked_for_first() {
    let (_guard, mut alerts, mut resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-history-flood");
    let sources = SourcesSection { coinbase: Some(PublicSource { base_url: coinbase().await }), ..Default::default() };
    let mut checker = checker_reading(&dir, false, &sources);
    let quote = |mid| SourceQuote { source: "coinbase".into(), mid: fixed(mid), ts: TS, contract: None };
    let logged = |seq, mid| (Logged { seq, stamp: TS, market: BTC, quote: quote(mid) }, Some(AssetClass::Crypto));
    // A flood of quotes just past the tolerance fills the market and source's suspects. A quote far outside follows,
    // then one more near the edge.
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
    // Two EUR-USD quotes of Massive and a BTC quote of Coinbase are each due their history.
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
    let (started, fake) = (Instant::now(), Fake::holding(&[]));
    poll(&mut checker, &fake, &[]).await;
    assert!(started.elapsed() < Duration::from_secs(2), "the poll waits on no read: {:?}", started.elapsed());
    let progress = |checker: &Checker, seq: u64| {
        checker.suspects.iter().find(|suspect| suspect.seq == seq).unwrap().progress.clone()
    };
    assert_eq!(progress(&checker, 31).history_tried_ms, None, "Massive's second read waits for its first");
    checker.reads_finished().await;
    let took = started.elapsed();
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(progress(&checker, 30).history, Some(("1.0842".into(), "1.0842".into())), "all {PAGES} pages read");
    assert!(took >= Duration::from_millis(600 * (PAGES as u64 - 1)), "at Massive's pace: {took:?}");
    assert_eq!(progress(&checker, 32).history, Some(("100".into(), "100".into())), "Coinbase read beside it");
    assert!(progress(&checker, 31).history_tried_ms.is_some(), "Massive's second read starts once its first is in");
}

/// Serves Coinbase's stand-in for a test of its own, and returns its origin. Every window's trades are one trade at
/// `price`, 20 s past `TS`. The stand-in answers once `open` says so.
async fn coinbase_at(price: &'static str, open: tokio::sync::watch::Receiver<bool>) -> String {
    let app = axum::Router::new()
        .route(
            "/api/v3/brokerage/market/products/{product}/ticker",
            get(move || {
                let mut open = open.clone();
                async move {
                    open.wait_for(|open| *open).await.unwrap();
                    let time = chrono::DateTime::from_timestamp_millis(TS + 20_000).unwrap().to_rfc3339();
                    Json(json!({"trades": [{"trade_id": "1", "price": price, "size": "1", "time": time}]}))
                }
            }),
        )
        .route("/api/v3/brokerage/market/products/{product}/candles", get(|| async { Json(json!({"candles": []})) }));
    serve(app).await
}

#[tokio::test]
async fn a_read_longer_than_a_poll_goes_on_across_polls_and_its_verdict_is_taken() {
    let dir = data_dir("watch-quotes-history-slow");
    let (open, held) = tokio::sync::watch::channel(false);
    let sources = SourcesSection {
        coinbase: Some(PublicSource { base_url: coinbase_at("100", held).await }),
        ..Default::default()
    };
    let mut checker = checker_reading(&dir, false, &sources);
    checker.suspects.push(Suspect { progress: Progress::default(), ..judged(3, false) });
    let fake = Fake::holding(&[]);
    let started = Instant::now();
    poll(&mut checker, &fake, &[]).await;
    poll(&mut checker, &fake, &[]).await;
    assert!(started.elapsed() < Duration::from_secs(2), "no poll waits on the read: {:?}", started.elapsed());
    let tried = checker.suspects[0].progress.history_tried_ms;
    assert_eq!((tried.is_some(), &checker.suspects[0].progress.history), (true, &None), "in flight across both");
    open.send(true).unwrap();
    checker.reads_finished().await;
    poll(&mut checker, &fake, &[]).await;
    let progress = &checker.suspects[0].progress;
    assert_eq!(progress.history, Some(("100".into(), "100".into())), "its verdict taken");
    assert_eq!(progress.history_tried_ms, tried, "from the one read, not started again");
    assert!(progress.paged);
}

#[tokio::test]
async fn a_history_that_would_let_a_suspect_go_under_a_class_the_copy_no_longer_gives_waits_for_its_class() {
    let dir = data_dir("watch-quotes-history-reclassed");
    // The replaced copy lists BTC as a share, and holds the same quote.
    let quotes = QUOTES.iter().map(|(seq, mid)| prices(*seq, BTC, &[("coinbase", mid, TS, None)]));
    let entries: Vec<_> = std::iter::once(listing(1, BTC, AssetClass::Equity)).chain(quotes).collect();
    write_segment(&dir.join("copy"), 1, &entries);
    mark_checked(&dir.join("copy"));
    let (_open, held) = tokio::sync::watch::channel(true);
    // The published trades lie 13.7 bps from the quote at 102.5. That is inside crypto's 15 bps, and outside a share's
    // 10 bps.
    let base_url = coinbase_at("102.36", held).await;
    let mut checker = checker_reading(
        &dir,
        false,
        &SourcesSection { coinbase: Some(PublicSource { base_url }), ..Default::default() },
    );
    checker.suspects.push(Suspect { progress: Progress::default(), ..judged(3, false) });
    let fake = Fake::holding(&[]);
    poll_read(&mut checker, &fake).await;
    poll(&mut checker, &fake, &[]).await;
    let suspect = &checker.suspects[0];
    assert_eq!((suspect.class, suspect.tolerance_bps), (AssetClass::Equity, 10), "kept, judged again as a share");
    assert_eq!(suspect.progress.history, None);
    checker.reads_finished().await;
    poll_read(&mut checker, &fake).await;
    poll(&mut checker, &fake, &[]).await;
    let progress = &checker.suspects[0].progress;
    assert!(progress.history.is_some() && progress.paged, "false under the share's tolerance: {progress:?}");
}

#[tokio::test]
async fn a_check_that_would_let_a_suspect_go_while_the_copy_is_unchecked_is_kept_and_taken_before_its_history() {
    let (_guard, mut alerts, _resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-history-deferred");
    let (_open, held) = tokio::sync::watch::channel(true);
    // The published trades at 100 put the quote at 102.5 outside even rule set 2's tolerance.
    let sources = SourcesSection {
        coinbase: Some(PublicSource { base_url: coinbase_at("100", held).await }),
        ..Default::default()
    };
    let mut checker = checker_reading(&dir, false, &sources);
    checker.suspects.push(judged(3, false));
    // Rule set 2 widens crypto's tolerance to 50 bps, and the record puts the quote within it. Meanwhile, the copy is
    // unchecked.
    std::fs::remove_file(dir.join("copy").join(crate::standby::backfill::CHECKED)).unwrap();
    let fake = Fake::holding(&[]);
    *fake.rules.lock().unwrap() = (2, 50);
    poll(&mut checker, &fake, &[]).await;
    let ends = "under rule set 2 the quote lies within the watcher's record";
    let deferred = checker.suspects[0].progress.ends.clone();
    assert_eq!(deferred, Some(Deferred { rules: 2, how: ends.into() }), "kept while the copy cannot say its class");
    assert_eq!(checker.suspects[0].progress.history_tried_ms, None, "its history not asked for");
    drop(checker);
    // The copy is checked again, with the same class. The next run ends the suspect before any history puts it
    // outside.
    mark_checked(&dir.join("copy"));
    let mut again = checker_reading(&dir, false, &sources);
    poll_read(&mut again, &fake).await;
    poll(&mut again, &fake, &[]).await;
    assert!(again.suspects.is_empty(), "let go as the check under rule set 2 found");
    assert!(!raised(&mut alerts, "alert").contains(&"watch_quote_false".to_owned()), "never paged");
}

#[tokio::test]
async fn a_check_kept_while_the_copy_is_unchecked_is_dropped_once_the_rule_set_moves_and_the_quote_judged_again() {
    let (_guard, mut alerts, _resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-history-deferred-moved");
    let (_open, held) = tokio::sync::watch::channel(true);
    let sources = SourcesSection {
        coinbase: Some(PublicSource { base_url: coinbase_at("100", held).await }),
        ..Default::default()
    };
    let mut checker = checker_reading(&dir, false, &sources);
    checker.suspects.push(judged(3, false));
    // Under rule set 2, at 50 bps, the record puts the quote within, while the copy is unchecked.
    std::fs::remove_file(dir.join("copy").join(crate::standby::backfill::CHECKED)).unwrap();
    let fake = Fake::holding(&[]);
    *fake.rules.lock().unwrap() = (2, 50);
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(checker.suspects[0].progress.ends.as_ref().map(|deferred| deferred.rules), Some(2));
    // Rule set 3 narrows crypto back to 15 bps before the copy is checked again, with the same class.
    *fake.rules.lock().unwrap() = (3, 15);
    mark_checked(&dir.join("copy"));
    poll_read(&mut checker, &fake).await;
    poll(&mut checker, &fake, &[]).await;
    let suspect = &checker.suspects[0];
    assert_eq!((suspect.rules_version, &suspect.progress.ends), (3, &None), "judged again under rule set 3");
    assert!(suspect.progress.paged, "false under rule set 3: {:?}", suspect.progress);
    assert!(raised(&mut alerts, "alert").contains(&"watch_quote_false".to_owned()));
}

#[tokio::test]
async fn a_check_kept_under_a_rule_set_since_replaced_is_made_again_though_the_quotes_tolerance_did_not_move() {
    let (_guard, mut alerts, _resolutions) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-history-deferred-rechecked");
    let (_open, held) = tokio::sync::watch::channel(true);
    let sources = SourcesSection {
        coinbase: Some(PublicSource { base_url: coinbase_at("100", held).await }),
        ..Default::default()
    };
    let mut checker = checker_reading(&dir, false, &sources);
    checker.suspects.push(judged(3, false));
    // Under rule set 2, at 50 bps, the record puts the quote within, while the copy is unchecked.
    std::fs::remove_file(dir.join("copy").join(crate::standby::backfill::CHECKED)).unwrap();
    let fake = Fake::holding(&[]);
    *fake.rules.lock().unwrap() = (2, 50);
    poll(&mut checker, &fake, &[]).await;
    // Rule set 3 leaves crypto's tolerance as it was, and the copy is checked again. The first check, made again under
    // rule set 3, lets the quote go before the published trades at 100 could put it outside.
    *fake.rules.lock().unwrap() = (3, 50);
    mark_checked(&dir.join("copy"));
    poll_read(&mut checker, &fake).await;
    poll(&mut checker, &fake, &[]).await;
    assert!(checker.suspects.is_empty(), "let go under rule set 3");
    assert!(!raised(&mut alerts, "alert").contains(&"watch_quote_false".to_owned()), "never paged");
}

#[tokio::test]
async fn a_quote_from_a_venue_whose_history_the_watcher_cannot_read_counts_as_unchecked() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-unread-venue");
    bitstamp_copy(&dir, AssetClass::Crypto);
    let fake = Fake::holding(&[5]);
    let mut checker = checker(&dir, false);
    // The node config's Bitstamp connection quotes BTC. No history adapter reads Bitstamp.
    let suspect = judged(3, false);
    checker.suspects.push(Suspect { source: "bitstamp".into(), progress: Progress::default(), ..suspect });
    poll(&mut checker, &fake, &[5]).await;
    let bitstamp = SourceLabel { market: BTC.to_string(), source: "bitstamp".into() };
    assert_eq!(checker.metrics.unchecked.get_or_create(&bitstamp).get(), 1, "counted as unchecked");
    assert!(checker.suspects.is_empty(), "let go");
    assert!(!raised(&mut alerts, "alert").iter().any(|name| name == "watch_quote_false"), "never paged");
}

/// Writes the checked copy in `dir` with a listing of BTC as `class`, and a Bitstamp quote of BTC at 102.5 at seq 3.
/// Then marks the copy checked.
fn bitstamp_copy(dir: &Path, class: AssetClass) {
    let entries = [listing(1, BTC, class), prices(3, BTC, &[("bitstamp", "102.5", TS, None)])];
    write_segment(&dir.join("copy"), 1, &entries);
    mark_checked(&dir.join("copy"));
}

#[tokio::test]
async fn a_quote_whose_history_cannot_judge_it_counts_as_unchecked_once_across_a_change_of_its_class() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-unread-venue-reclassed");
    // The copy lists BTC as a share, while the suspect was judged as crypto.
    bitstamp_copy(&dir, AssetClass::Equity);
    let fake = Fake::holding(&[5]);
    let mut checker = checker(&dir, false);
    checker.suspects.push(Suspect { source: "bitstamp".into(), progress: Progress::default(), ..judged(3, false) });
    let bitstamp = SourceLabel { market: BTC.to_string(), source: "bitstamp".into() };
    // The first history cannot judge the quote. The copy's class judges it again as a share, and it stays outside.
    poll(&mut checker, &fake, &[5]).await;
    let suspect = &checker.suspects[0];
    assert_eq!((suspect.class, suspect.progress.unjudged), (AssetClass::Equity, false), "judged again as a share");
    assert_eq!(checker.metrics.unchecked.get_or_create(&bitstamp).get(), 0, "not counted while the copy reclasses it");
    // The second history cannot judge it either, and the copy confirms the share's end.
    poll(&mut checker, &fake, &[5]).await;
    assert!(checker.suspects.is_empty(), "let go");
    assert_eq!(checker.metrics.unchecked.get_or_create(&bitstamp).get(), 1, "counted once");
    assert!(!raised(&mut alerts, "alert").iter().any(|name| name == "watch_quote_false"), "never paged");
}

/// Runs the start after a restart whose stored file holds the suspect of the quote at seq 3, with `progress`. The
/// start's record is empty. Rule set 2 gives quotes a window of `window` seconds either side, and crypto a tolerance
/// of `tolerance` basis points. Coinbase's published trades at 100 put the quote at 102.5 outside either tolerance.
/// Returns the start's check after two polls, both past the publication of the widest window's history.
async fn restarted(name: &str, progress: Progress, (window, tolerance): (u32, u16)) -> Checker {
    let dir = data_dir(&format!("watch-quotes-history-restart-{name}"));
    let kept = Kept { suspects: vec![Suspect { progress, ..judged(3, false) }], ..Kept::default() };
    KeptFile::in_dir(&dir).save(&kept).unwrap();
    let (_open, held) = tokio::sync::watch::channel(true);
    let sources = SourcesSection {
        coinbase: Some(PublicSource { base_url: coinbase_at("100", held).await }),
        ..Default::default()
    };
    let mut again = checker_reading(&dir, false, &sources);
    forget_books(&again);
    let fake = Fake::holding(&[5]);
    (*fake.rules.lock().unwrap(), *fake.window.lock().unwrap()) = ((2, tolerance), window);
    let later = NOW + 400;
    poll_at(&mut again, &fake, later, &[]).await;
    again.reads_finished().await;
    poll_at(&mut again, &fake, later, &[]).await;
    again
}

/// Returns how many quotes of Coinbase's BTC `checker` counted as unchecked.
fn unchecked(checker: &Checker) -> u64 {
    let coinbase = SourceLabel { market: BTC.to_string(), source: "coinbase".into() };
    checker.metrics.unchecked.get_or_create(&coinbase).get()
}

#[tokio::test]
async fn after_a_restart_a_quote_is_judged_on_its_stored_range_or_let_go_unchecked_and_never_paged_on_history_alone() {
    let (_guard, mut alerts, _resolutions) = capture_alerts_and_resolutions();
    // Rule set 2 widens crypto's tolerance to 50 bps, and the range of 100 to 102 that the first check stored puts the
    // quote inside. Or rule set 2 widens the window to 400 s either side, which the empty record holds no book of.
    for (name, terms, counted) in [("tolerance", (30, 50), 0), ("window", (400, 15), 1)] {
        let again = restarted(name, Progress::default(), terms).await;
        assert!(again.suspects.is_empty(), "{name}: let go");
        assert_eq!(unchecked(&again), counted, "{name}: counted as unchecked only when no range judged the quote");
        assert!(!raised(&mut alerts, "alert").contains(&"watch_quote_false".to_owned()), "{name}: never paged");
    }
}

#[tokio::test]
async fn after_a_restart_a_decision_stored_under_another_rule_set_is_made_again_on_the_stored_range() {
    let (_guard, mut alerts, _resolutions) = capture_alerts_and_resolutions();
    // Under rule set 1, the published history put the quote inside, while the copy could not say its class.
    let how = "the quote lies within its source's published history, 102.4 to 102.4".to_owned();
    let progress = Progress { history: None, ends: Some(Deferred { rules: 1, how }), ..Progress::default() };
    for (name, terms, counted) in [("deferred-tolerance", (30, 50), 0), ("deferred-window", (400, 15), 1)] {
        let again = restarted(name, progress.clone(), terms).await;
        assert!(again.suspects.is_empty(), "{name}: let go");
        assert_eq!(unchecked(&again), counted, "{name}: counted as unchecked only when no range judged the quote");
        assert!(!raised(&mut alerts, "alert").contains(&"watch_quote_false".to_owned()), "{name}: never paged");
    }
}
