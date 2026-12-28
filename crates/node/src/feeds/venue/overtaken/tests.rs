//! The stamp margin on recordings of Massive's futures feed, timing only (no price or symbol): the
//! pongs that overtook queued quotes on a busy connection far behind, the node's own contracts held
//! 9 s behind, and a busy connection held 9 s behind.

use std::collections::BTreeMap;
use std::time::Duration;

use engine_core::Fixed;
use engine_core::types::Millis;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::config::{Venue, VenueConnection, VenueSymbol};
use crate::feeds::tests::fake::fast;
use crate::feeds::venue::{Book, Credentials, VenueFeed, tls_config};

/// Where a recording's times start on the feed's clock.
const BASE_MS: Millis = 1_800_000_000_000;

/// A Massive feed at `path` that is never run.
fn massive(path: &str) -> VenueFeed {
    let conn = VenueConnection {
        venue: Venue::Massive,
        url: format!("wss://socket.massive.com{path}"),
        api_key_env: None,
        api_key_secret: None,
        oauth: None,
        key_pair: None,
        warm: None,
        stamp_margin: None,
        symbols: vec![VenueSymbol { market: 20, symbol: "ESH7".into(), contract: Some("ESH7".into()) }],
    };
    VenueFeed::new(conn, Credentials::Public, fast(Duration::from_secs(10)), tls_config().unwrap(), mpsc::channel(1).0)
}

/// A quote for the feed's symbol stamped `ts`.
fn book(ts: Millis) -> Book {
    Book { symbol: "ESH7".into(), bid: Fixed::from_int(1), ask: Fixed::from_int(2), ts }
}

/// What a recording's quotes came to on `feed`: how many were past the margin, each of which would end
/// the connection, and the most any kept was stamped before the newest ping answered when it was read.
fn replay(feed: &mut VenueFeed, recording: &str) -> (usize, Millis) {
    let (mut payloads, mut sent) = (BTreeMap::new(), BTreeMap::new());
    let (mut newest, mut dropped, mut worst_kept) = (None, 0, Millis::MIN);
    let started = Instant::now();
    for line in recording.lines().filter(|line| !line.starts_with('#')) {
        let fields: Vec<&str> = line.split(' ').collect();
        match fields[..] {
            ["p", n, ms] => {
                let ms = BASE_MS + ms.parse::<Millis>().unwrap();
                let at = started + Duration::from_millis(u64::try_from(ms - BASE_MS).unwrap());
                payloads.insert(n, feed.delay.sent(at, ms));
                sent.insert(n, ms);
            }
            ["a", n] => {
                if feed.delay.answered(&payloads[n]).is_some() {
                    newest = Some(sent[n]);
                }
            }
            ["q", ms] => {
                let ts = BASE_MS + ms.parse::<Millis>().unwrap();
                if feed.overtaken(&book(ts)) {
                    dropped += 1;
                } else if let Some(newest) = newest {
                    worst_kept = worst_kept.max(newest - ts);
                }
            }
            _ => panic!("unreadable line {line:?}"),
        }
    }
    (dropped, worst_kept)
}

#[test]
fn a_pong_ahead_of_older_quotes_drops_them_and_keeps_every_quote_within_the_margin() {
    let mut feed = massive("/futures");
    let (dropped, worst_kept) = replay(&mut feed, include_str!("every_contract_far_behind.txt"));
    // Pongs 12 and 15 of the recording overtook quotes stamped up to 18 s before their pings: the first
    // such quote ends the connection, and every one after it is past the margin too.
    assert_eq!(dropped, 154);
    assert!(worst_kept <= 2_000, "kept a quote stamped {worst_kept} ms before its ping");
    assert!(feed.overtake_alerted, "the drop is alerted until a quote is kept");
    // A quote stamped after the newest answered ping is kept, and resolves the alert.
    assert!(!feed.overtaken(&book(BASE_MS + 60_000)));
    assert!(!feed.overtake_alerted);
}

#[test]
fn the_node_contracts_held_9_s_behind_drop_nothing() {
    let mut feed = massive("/futures");
    let (dropped, worst_kept) = replay(&mut feed, include_str!("node_contracts_9s_behind.txt"));
    assert_eq!(dropped, 0);
    // Every quote read after a pong was stamped after its ping went out.
    assert!(worst_kept < 0, "{worst_kept}");
    assert!(!feed.overtake_alerted);
}

#[test]
fn a_busy_connection_held_9_s_behind_keeps_its_overtaken_quotes_within_the_margin() {
    let mut feed = massive("/futures");
    let (dropped, worst_kept) = replay(&mut feed, include_str!("every_contract_9s_behind.txt"));
    // Its pongs overtook up to 1.3 s of quotes, inside the margin, so the age bound holds with it.
    assert_eq!(dropped, 0);
    let margin = Millis::try_from(feed.stamp_margin.unwrap().as_millis()).unwrap();
    assert!((1_000..=margin).contains(&worst_kept), "{worst_kept}");
}

#[test]
fn a_connection_without_a_margin_drops_nothing() {
    let mut feed = massive("/forex");
    let (dropped, _) = replay(&mut feed, include_str!("every_contract_far_behind.txt"));
    assert_eq!(dropped, 0);
}
