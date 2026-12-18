//! Massive's and Alpaca's quiet books re-dated by pings, against loopback vendors that send a quote
//! only when it changes and answer pings: how long a market goes unpriced on a scripted quiet stream
//! (against the gaps the vendor's own quotes leave), that re-dating stops when the vendor stops
//! answering or quotes one side only, and that it never runs into a session closure.

use std::time::Duration;

use engine_core::command::Command;
use engine_core::types::{MarketId, Millis};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, sleep_until, timeout, timeout_at};
use tokio_tungstenite::tungstenite::Message;

use crate::clock::now_ms;
use crate::config::Venue;
use crate::feeds::tests::fake::{
    Conn, WAIT, accept, listen, next_text, rfc3339, send, spawn_feed, spawn_feed_into, stream,
};
use crate::feeds::tests::rwa_support::around_the_clock;
use crate::feeds::tests::scenario::Node;
use crate::feeds::venue::Timing;
use crate::sequencer::Request;
use crate::test_support::dev_config;

/// Pings often enough to re-date a quiet quote many times over a market's `max_age_ms`.
const TIMING: Timing = Timing {
    interval: Duration::from_millis(10),
    timeout: WAIT,
    reconnect_min: Duration::from_millis(10),
    reconnect_max: Duration::from_millis(40),
    stale_after: Duration::from_secs(1),
    ping_interval: Duration::from_millis(50),
    max_delay: Duration::from_secs(2),
};
/// The dev markets' `max_age_ms`.
const MAX_AGE_MS: Millis = 1_000;
/// A quiet vendor's quotes, as offsets from the first, each over `MAX_AGE_MS` after the one before.
const QUOTES_AT: [u64; 3] = [0, 2_200, 4_400];
/// Where the measured session ends, as an offset from the first quote.
const SESSION_MS: Millis = 5_500;

/// One vendor feed to measure: its venue, path, symbol and how it writes a quote.
struct Case {
    name: &'static str,
    venue: Venue,
    path: &'static str,
    symbol: &'static str,
    quote: fn(Millis) -> String,
    /// The same symbol's quote with one side quoting nothing.
    one_sided: fn(Millis) -> String,
}

fn cases() -> [Case; 4] {
    [
        Case {
            name: "massive forex",
            venue: Venue::Massive,
            path: "/forex",
            symbol: "EUR-USD",
            quote: |ts| format!(r#"[{{"ev":"C","p":"EUR/USD","x":44,"b":1.1,"a":1.1002,"t":{ts}}}]"#),
            one_sided: |ts| format!(r#"[{{"ev":"C","p":"EUR/USD","x":44,"b":1.1,"t":{ts}}}]"#),
        },
        Case {
            name: "massive futures",
            venue: Venue::Massive,
            path: "/futures",
            symbol: "GCZ6",
            one_sided: |ts| format!(r#"[{{"ev":"Q","sym":"GCZ6","bp":"4200.1","bs":10,"bt":{ts},"t":{ts}}}]"#),
            quote: |ts| {
                format!(
                    r#"[{{"ev":"Q","sym":"GCZ6","bp":"4200.1","bs":10,"bt":{ts},"ap":"4200.3","as":"12","at":{ts},"t":{ts}}}]"#
                )
            },
        },
        Case {
            name: "massive stocks",
            venue: Venue::Massive,
            path: "/stocks",
            symbol: "AAPL",
            one_sided: |ts| format!(r#"[{{"ev":"Q","sym":"AAPL","bp":230,"bs":10,"t":{ts}}}]"#),
            quote: |ts| format!(r#"[{{"ev":"Q","sym":"AAPL","bp":230,"bs":10,"ap":230.02,"as":12,"t":{ts}}}]"#),
        },
        Case {
            name: "alpaca sip",
            venue: Venue::Alpaca,
            path: "/v2/sip",
            symbol: "AAPL",
            one_sided: |ts| format!(r#"[{{"T":"q","S":"AAPL","bp":230,"bs":3,"ap":0,"as":0,"t":"{}"}}]"#, rfc3339(ts)),
            quote: |ts| format!(r#"[{{"T":"q","S":"AAPL","bp":230,"bs":3,"ap":230.02,"as":2,"t":"{}"}}]"#, rfc3339(ts)),
        },
    ]
}

/// The length of each gap in `[from, end]` with no quote in force, where each stamp keeps a market
/// priced for `max_age` after it. With no stamp the whole span is one gap.
fn unpriced(stamps: &[Millis], from: Millis, end: Millis, max_age: Millis) -> Vec<Millis> {
    let mut sorted = stamps.to_vec();
    sorted.sort_unstable();
    let (mut gaps, mut priced_to) = (vec![], from);
    for ts in sorted {
        if ts > priced_to {
            gaps.push(ts - priced_to);
        }
        priced_to = priced_to.max(ts + max_age);
    }
    if end > priced_to {
        gaps.push(end - priced_to);
    }
    gaps
}

#[test]
fn unpriced_counts_the_time_no_stamp_covers() {
    assert_eq!(unpriced(&[], 0, 10_000, 1_000), [10_000]);
    assert_eq!(unpriced(&[0, 500, 1_200], 0, 2_000, 1_000), Vec::<Millis>::new());
    assert_eq!(unpriced(&[0, 2_200, 4_400], 0, 5_500, 1_000), [1_200, 1_200, 100]);
    assert_eq!(unpriced(&[4_400, 0], 0, 5_000, 1_000), [3_400]);
    assert_eq!(unpriced(&[300], 0, 1_000, 1_000), [300]);
}

/// Completes `case`'s login on `ws`, which its feed opened, then returns it ready to send quotes.
async fn login(case: &Case, mut ws: Conn, first: String) -> Conn {
    if case.venue == Venue::Massive {
        assert!(first.contains(r#""action":"auth""#), "{first}");
        send(&mut ws, &[r#"[{"ev":"status","status":"auth_success","message":"authenticated"}]"#.to_owned()]).await;
        assert!(next_text(&mut ws).await.contains(r#""action":"subscribe""#));
        send(&mut ws, &[r#"[{"ev":"status","status":"success","message":"subscribed"}]"#.to_owned()]).await;
    } else {
        send(&mut ws, &[r#"[{"T":"success","msg":"authenticated"}]"#.to_owned()]).await;
        assert!(next_text(&mut ws).await.contains(r#""action":"subscribe""#));
    }
    ws
}

/// Sends `messages` to the feed at their offsets from now, answering its pings, until aborted.
fn scripted(mut ws: Conn, messages: Vec<(Duration, String)>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let start = Instant::now();
        let mut script = messages.into_iter();
        let mut next = script.next();
        loop {
            let due = next.as_ref().map_or(start + Duration::from_secs(3_600), |(at, _)| start + *at);
            tokio::select! {
                read = ws.next() => if !matches!(read, Some(Ok(_))) { return },
                () = sleep_until(due) => if let Some((_, text)) = next.take() {
                    if ws.send(Message::text(text)).await.is_err() { return }
                    next = script.next();
                },
            }
        }
    })
}

/// Reads `ws`, answering its pings, until `stop`, then holds it open and reads nothing.
fn answering_until(mut ws: Conn, stop: oneshot::Receiver<()>) -> JoinHandle<()> {
    tokio::spawn(async move {
        tokio::pin!(stop);
        loop {
            tokio::select! {
                _ = &mut stop => break,
                read = ws.next() => if !matches!(read, Some(Ok(_))) { return },
            }
        }
        sleep(Duration::from_secs(3_600)).await;
    })
}

/// The stamps of every price `rx` takes until `end`, as host time.
async fn stamps_until(rx: &mut mpsc::Receiver<Request>, end: Instant) -> Vec<Millis> {
    let mut stamps = vec![];
    while let Ok(Some(request)) = timeout_at(end, rx.recv()).await {
        if let Request::Submit { cmd: Command::Prices { quotes, .. }, .. } = request {
            stamps.push(quotes[0].ts);
        }
    }
    stamps
}

/// One session of `case`: a quote at each of `QUOTES_AT` and nothing between, with every ping
/// answered. Returns the unpriced gaps the vendor's quotes alone leave, and those of what the feed
/// sequences.
async fn session(case: &Case) -> (Vec<Millis>, Vec<Millis>) {
    let (listener, url) = listen().await;
    let (mut rx, _feed) = spawn_feed(case.venue, &format!("{url}{}", case.path), &[(1, case.symbol)], TIMING);
    let (ws, first) = accept(&listener).await;
    let ws = login(case, ws, first).await;
    let started = Instant::now();
    let first_ms = now_ms();
    let script =
        QUOTES_AT.iter().map(|at| (Duration::from_millis(*at), (case.quote)(first_ms + *at as Millis))).collect();
    let _vendor = scripted(ws, script);
    let measured = stamps_until(&mut rx, started + Duration::from_millis(SESSION_MS as u64)).await;
    let end = first_ms + SESSION_MS;
    let sent: Vec<Millis> = QUOTES_AT.iter().map(|at| first_ms + *at as Millis).collect();
    (unpriced(&sent, first_ms, end, MAX_AGE_MS), unpriced(&measured, first_ms, end, MAX_AGE_MS))
}

#[tokio::test]
async fn a_quiet_vendor_book_stays_priced_through_gaps_its_own_quotes_leave() {
    let sessions = cases().map(|case| async move { (case.name, session(&case).await) });
    let results = futures_util::future::join_all(sessions).await;
    for (name, (before, after)) in results {
        println!("{name}: unpriced before {before:?} ms, after {after:?} ms");
        assert_eq!(before.len(), 3, "{name}: the scripted stream's own quotes leave three gaps");
        let after_total: Millis = after.iter().sum();
        // A ping is 50 ms apart, and a busy runner may stall a few.
        assert!(after_total <= 300, "{name}: unpriced {after:?} ms with re-dating");
    }
}

#[tokio::test]
async fn a_vendor_that_stops_answering_pings_is_redated_no_more() {
    for case in cases() {
        let (listener, url) = listen().await;
        let (mut rx, _feed) = spawn_feed(case.venue, &format!("{url}{}", case.path), &[(1, case.symbol)], TIMING);
        let (ws, first) = accept(&listener).await;
        let mut ws = login(&case, ws, first).await;
        send(&mut ws, &[(case.quote)(now_ms())]).await;
        // It answers pings while it reads: the quote is re-dated at least twice.
        let (stop, stopped) = oneshot::channel();
        let _vendor = answering_until(ws, stopped);
        for _ in 0..3 {
            timeout(WAIT, rx.recv()).await.expect("a quote in time").expect("feed running");
        }
        // Then the vendor holds the connection open and reads nothing, so no ping is answered. A
        // repeat the last answer deferred may still fire within the refresh margin, and then none.
        stop.send(()).expect("vendor running");
        let quiet = async { while timeout(Duration::from_secs(1), rx.recv()).await.is_ok() {} };
        timeout(Duration::from_secs(4), quiet).await.unwrap_or_else(|_| panic!("{}: quotes with no answer", case.name));
    }
}

#[tokio::test]
async fn a_vendor_book_is_not_redated_past_its_markets_closure() {
    const AAPL: MarketId = 40;
    for case in cases().into_iter().filter(|case| case.symbol == "AAPL") {
        // A one-second closure well inside the 5 s re-dating window after the quote is read, set afresh
        // for each vendor.
        let start = now_ms();
        let closure = (start + 2_000, start + 3_000);
        let mut genesis = dev_config().genesis;
        genesis.markets.iter_mut().filter(|market| market.id == AAPL).for_each(|market| {
            market.schedule = around_the_clock(Some(closure));
        });
        let node = Node::boot("closing-vendor", &genesis).await;
        let applied = node.record();
        let (listener, url) = listen().await;
        let timing = Timing { timeout: WAIT * 2, ..TIMING };
        spawn_feed_into(node.tx.clone(), case.venue, &format!("{url}{}", case.path), &[(AAPL, "AAPL")], timing);
        let (ws, first) = accept(&listener).await;
        let mut ws = login(&case, ws, first).await;
        let read_ts = now_ms();
        assert!(read_ts < start + 1_000, "set up too slowly for the closure to come after the quote");
        send(&mut ws, &[(case.quote)(read_ts)]).await;
        let _vendor = stream(ws, Vec::new);
        sleep(Duration::from_millis((closure.1 + 1_500 - now_ms()).max(0) as u64)).await;
        let stamps: Vec<Millis> = applied
            .lock()
            .expect("recorder")
            .iter()
            .filter_map(|(_, cmd, _)| match cmd {
                Command::Prices { market: AAPL, quotes } => Some(quotes[0].ts),
                _ => None,
            })
            .collect();
        assert!(stamps.iter().any(|ts| *ts > read_ts), "{}: never re-dated before the closure: {stamps:?}", case.name);
        assert!(stamps.iter().all(|ts| *ts < closure.0), "{}: re-dated into the closure: {stamps:?}", case.name);
    }
}

#[tokio::test]
async fn a_vendor_quote_with_a_side_quoting_nothing_ends_the_redating_of_the_book_before_it() {
    for case in cases() {
        let (listener, url) = listen().await;
        let (mut rx, _feed) = spawn_feed(case.venue, &format!("{url}{}", case.path), &[(1, case.symbol)], TIMING);
        let (ws, first) = accept(&listener).await;
        let mut ws = login(&case, ws, first).await;
        send(&mut ws, &[(case.quote)(now_ms())]).await;
        // The vendor answers pings, and 400 ms on sends a quote with no ask.
        let one_sided_at = now_ms() + 400;
        let _vendor = scripted(ws, vec![(Duration::from_millis(400), (case.one_sided)(one_sided_at))]);
        let stamps = stamps_until(&mut rx, Instant::now() + Duration::from_millis(2_000)).await;
        // Re-dated up to the one-sided quote, by pings sent before it, and by none after.
        assert!(stamps.iter().any(|ts| *ts + 100 > one_sided_at), "{}: not re-dated before it: {stamps:?}", case.name);
        assert!(
            stamps.iter().all(|ts| *ts <= one_sided_at + 100),
            "{}: re-dated after the one-sided quote: {stamps:?}",
            case.name
        );
    }
}
