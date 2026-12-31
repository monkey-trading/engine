//! These tests check the states that the node puts a watcher in from its reads, the gauge and `watchers_below_two`.

use std::sync::Arc;
use std::time::Duration;

use alloy::primitives::{Address, B256};
use engine_wire::watcher::{Health, Position, Providers, STATUS_VERSION, StatusSigner, WatcherStatus};

use super::alert::Below;
use super::{Failure, Feed, Reading, classify, count};
use crate::clock::test_clock::TestClock;
use crate::config::WatcherSection;
use crate::metrics::WatcherStateLabel;
use crate::test_support::capture_alerts_and_resolutions;

const NOW: u64 = 1_800_000_000_000;
/// The deployment that each status names and the node serves.
const DEPLOYMENT: (u64, [u8; 20]) = (31337, [2; 20]);

/// A status that a healthy watcher signs at `at`, its copy at the head.
fn status(at: u64) -> WatcherStatus {
    WatcherStatus {
        version: STATUS_VERSION,
        signer: StatusSigner { address: format!("{:#x}", Address::repeat_byte(1)), pq_public_key: String::new() },
        release: "0.1.0".to_owned(),
        chain_id: 31337,
        vault: format!("{:#x}", Address::repeat_byte(2)),
        signed_at_ms: at,
        copy: Some(Position { seq: 10, stamp_ms: at }),
        operator_head_seq: Some(10),
        checkpoint: None,
        checks: Vec::new(),
        providers: Providers { total: 3, majority: true },
        proving: None,
    }
}

fn verified(at: u64) -> Reading {
    Reading { verified: Some((status(at), at)), failed: None, read: true }
}

fn section(byte: u8) -> WatcherSection {
    WatcherSection {
        url: format!("https://watcher-{byte}.example"),
        address: Address::repeat_byte(byte),
        pq_key_id: B256::repeat_byte(byte),
        danger_accept_invalid_certs: false,
    }
}

#[test]
fn a_watcher_read_nothing_or_unanswered_is_silent() {
    let unread = classify(&Reading::default(), NOW, NOW);
    assert!(matches!(unread, Health::Silent { .. }), "{unread:?}");
    let refused =
        Reading { failed: Some(Failure::Unanswered("connection refused".into())), read: true, ..Default::default() };
    let Health::Silent { reason } = classify(&refused, NOW, NOW) else { panic!("silent") };
    assert!(reason.contains("connection refused"), "{reason}");
}

#[test]
fn a_fresh_status_is_healthy_and_turns_silent_two_intervals_on_naming_the_failed_read() {
    assert_eq!(classify(&verified(NOW), NOW + 60_000, NOW + 60_000), Health::Healthy);
    let mut reading = verified(NOW);
    reading.failed = Some(Failure::Unanswered("connection refused".into()));
    assert_eq!(classify(&reading, NOW + 60_000, NOW + 60_000), Health::Healthy, "a status within two intervals counts");
    let Health::Silent { reason } = classify(&reading, NOW + 60_001, NOW + 60_001) else { panic!("silent") };
    assert!(reason.contains("60 s old") && reason.contains("connection refused"), "{reason}");
}

/// A read that the watcher does not answer leaves it unverified after an answer that failed its checks, though the
/// status that verified before it is still fresh. Only an answer that verifies ends the state.
#[test]
fn a_failed_read_after_an_unverified_answer_leaves_the_watcher_unverified() {
    let (feed, writers) = Feed::new(&[section(1)], DEPLOYMENT, Arc::new(TestClock::at(NOW as i64)), None);
    writers[0].record(Ok(status(NOW)), NOW);
    writers[0].record(Err(Failure::Unverified("the signatures do not verify".into())), NOW + 10_000);
    writers[0].record(Err(Failure::Unanswered("the read failed: timed out".into())), NOW + 20_000);
    let unverified = Health::Unverified { reason: "the signatures do not verify".into() };
    assert_eq!(feed.view().watchers[0].health, unverified);
    writers[0].record(Ok(status(NOW + 30_000)), NOW + 30_000);
    assert_eq!(feed.view().watchers[0].health, Health::Healthy);
}

#[test]
fn a_status_that_does_not_verify_is_unverified_whatever_the_watcher_signed_before() {
    let mut reading = verified(NOW);
    reading.failed = Some(Failure::Unverified("the signatures do not verify".into()));
    assert_eq!(classify(&reading, NOW, NOW), Health::Unverified { reason: "the signatures do not verify".into() });
}

#[test]
fn a_watcher_without_a_majority_of_its_providers_is_behind() {
    let mut reading = verified(NOW);
    reading.verified.as_mut().unwrap().0.providers.majority = false;
    let Health::Behind { reasons } = classify(&reading, NOW, NOW) else { panic!("behind") };
    assert_eq!(reasons, ["no majority of its 3 chain providers agreed"]);
}

#[test]
fn an_older_status_answered_again_keeps_the_newer_one() {
    let (feed, writers) = Feed::new(&[section(1)], DEPLOYMENT, Arc::new(TestClock::at(NOW as i64)), None);
    writers[0].record(Ok(status(NOW)), NOW);
    writers[0].record(Ok(status(NOW - 30_000)), NOW + 1);
    let view = feed.view();
    assert_eq!(view.watchers[0].status.as_ref().unwrap().signed_at_ms, NOW);
    assert_eq!(view.watchers[0].received_at_ms, Some(NOW));
}

/// A status that a watcher signed an hour ahead of the node's clock gives way to the next status read, though that one
/// is older, as the watcher's clock was put right. One signed within two intervals ahead still holds.
#[test]
fn a_status_signed_far_ahead_gives_way_to_the_next_one_read() {
    let (feed, writers) = Feed::new(&[section(1)], DEPLOYMENT, Arc::new(TestClock::at(NOW as i64)), None);
    writers[0].record(Ok(status(NOW + 3_600_000)), NOW);
    writers[0].record(Ok(status(NOW)), NOW + 1);
    assert_eq!(feed.view().watchers[0].status.as_ref().unwrap().signed_at_ms, NOW);
    writers[0].record(Ok(status(NOW + 60_000)), NOW + 2);
    writers[0].record(Ok(status(NOW + 3)), NOW + 3);
    assert_eq!(feed.view().watchers[0].status.as_ref().unwrap().signed_at_ms, NOW + 60_000, "within two intervals");
}

#[test]
fn the_view_counts_the_healthy_watchers_and_the_gauge_each_state() {
    let clock = Arc::new(TestClock::at(NOW as i64));
    let (feed, writers) = Feed::new(&[section(1), section(2), section(3), section(4)], DEPLOYMENT, clock.clone(), None);
    assert!(!feed.read_each());
    writers[0].record(Ok(status(NOW)), NOW);
    let mut starved = status(NOW);
    starved.providers.majority = false;
    writers[1].record(Ok(starved), NOW);
    writers[2].record(Err(Failure::Unanswered("connection refused".into())), NOW);
    writers[3].record(Err(Failure::Unverified("the status names another address than the listed one".into())), NOW);
    assert!(feed.read_each());
    let view = feed.view();
    assert_eq!(view.healthy, 1);
    let gauge = prometheus_client::metrics::family::Family::default();
    count(&gauge, &view);
    for (state, watchers) in [("healthy", 1), ("behind", 1), ("silent", 1), ("unverified", 1)] {
        assert_eq!(gauge.get_or_create(&WatcherStateLabel { state }).get(), watchers, "{state}");
    }
    let json = serde_json::to_value(&view).unwrap();
    assert_eq!(json["watchers"][3]["state"], "unverified");
    assert_eq!(json["watchers"][1]["reasons"][0], "no majority of its 3 chain providers agreed");
    // Two intervals on, the healthy watcher's status is old too.
    clock.advance(Duration::from_millis(60_001));
    assert_eq!(feed.view().healthy, 0);
}

#[test]
fn below_two_healthy_raises_once_and_two_resolve_it() {
    let clock = Arc::new(TestClock::at(NOW as i64));
    let (feed, writers) = Feed::new(&[section(1), section(2), section(3)], DEPLOYMENT, clock, None);
    for writer in &writers {
        writer.record(Ok(status(NOW)), NOW);
    }
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let mut below = Below::default();
    below.observe(&feed.view());
    assert_eq!(
        resolved.try_recv().expect("the first round ends an earlier episode")["alert_resolved"],
        "watchers_below_two"
    );
    writers[2].record(Err(Failure::Unverified("the signatures do not verify".into())), NOW);
    below.observe(&feed.view());
    assert!(alerts.try_recv().is_err(), "two are still healthy");
    let mut starved = status(NOW);
    starved.providers.majority = false;
    writers[1].record(Ok(starved), NOW);
    below.observe(&feed.view());
    below.observe(&feed.view());
    let page = alerts.try_recv().expect("the page");
    assert_eq!(page["alert"], "watchers_below_two");
    assert!(alerts.try_recv().is_err(), "an episode pages once");
    writers[1].record(Ok(status(NOW)), NOW);
    below.observe(&feed.view());
    assert_eq!(resolved.try_recv().expect("the resolution")["alert_resolved"], "watchers_below_two");

    // An episode open when the reads stop, as at the end of a member's turn, ends there. Stopping with none open ends
    // nothing.
    below.stop();
    assert!(resolved.try_recv().is_err(), "no episode is open");
    writers[0].record(Err(Failure::Unverified("the signatures do not verify".into())), NOW);
    below.observe(&feed.view());
    assert_eq!(alerts.try_recv().expect("the page")["alert"], "watchers_below_two");
    below.stop();
    assert_eq!(resolved.try_recv().expect("the end at the stop")["alert_resolved"], "watchers_below_two");
}

/// An empty list raises `watchers_below_two` in a production build and pages nothing in a development one. Neither
/// starts any reads. The production build holds the episode in a task of the turn, and the episode ends when the turn's
/// tasks stop.
#[tokio::test]
async fn an_empty_list_pages_only_in_a_production_build_until_the_turn_ends() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let metrics = Arc::new(crate::metrics::Metrics::new());
    let mut tasks = tokio::task::JoinSet::new();
    let every = (Duration::from_secs(10), Duration::from_secs(1));
    let feed = Feed::new(&[], DEPLOYMENT, Arc::new(TestClock::at(NOW as i64)), None);
    assert!(super::spawn_every(feed, metrics.clone(), &mut tasks, every, false).unwrap().is_none());
    assert!(alerts.try_recv().is_err(), "the development build pages nothing");
    assert!(tasks.is_empty(), "the development build starts no task");

    let feed = Feed::new(&[], DEPLOYMENT, Arc::new(TestClock::at(NOW as i64)), None);
    assert!(super::spawn_every(feed, metrics, &mut tasks, every, true).unwrap().is_none());
    let page = alerts.try_recv().expect("the production build's page");
    assert_eq!(page["alert"], "watchers_below_two");
    assert_eq!(tasks.len(), 1, "a task of the turn holds the episode");
    tokio::task::yield_now().await;
    assert!(resolved.try_recv().is_err(), "the episode stays open while the turn runs");

    // The turn ends, and its tasks stop.
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    let end = resolved.try_recv().expect("the episode ends with the turn");
    assert!(crate::alerts::resolution::ends_episode(&page, &end), "{page:?} {end:?}");
}

/// The node stores each watcher's state as it last logged it, and logs a watcher again only when its state changes.
#[test]
fn the_states_logged_follow_each_change() {
    let (feed, writers) = Feed::new(&[section(1), section(2)], DEPLOYMENT, Arc::new(TestClock::at(NOW as i64)), None);
    writers[0].record(Ok(status(NOW)), NOW);
    writers[1].record(Ok(status(NOW)), NOW);
    let mut states = Vec::new();
    super::read::log_changes(&mut states, &feed.view());
    assert_eq!(states, ["healthy", "healthy"]);
    writers[1].record(Err(Failure::Unverified("the signatures do not verify".into())), NOW);
    super::read::log_changes(&mut states, &feed.view());
    assert_eq!(states, ["healthy", "unverified"]);
}

/// An answer with an error status is no answer, and the watcher is silent. An answer that lacks either signature
/// header fails its checks, and the watcher is unverified.
#[test]
fn an_error_status_is_no_answer_and_a_missing_signature_fails_the_checks() {
    use engine_wire::watcher::{STATUS_SIGNATURE_HEADER, STATUS_SIGNATURE_PQ_HEADER};
    use reqwest::StatusCode;
    use reqwest::header::{HeaderMap, HeaderValue};

    let unavailable = super::read::signatures(StatusCode::SERVICE_UNAVAILABLE, &HeaderMap::new());
    assert_eq!(unavailable, Err(Failure::Unanswered("it answered 503 Service Unavailable".into())));
    let mut headers = HeaderMap::new();
    headers.insert(STATUS_SIGNATURE_HEADER, HeaderValue::from_static("0x01"));
    let unsigned = super::read::signatures(StatusCode::OK, &headers);
    assert_eq!(unsigned, Err(Failure::Unverified(format!("its answer has no {STATUS_SIGNATURE_PQ_HEADER} header"))));
    headers.insert(STATUS_SIGNATURE_PQ_HEADER, HeaderValue::from_static("AQ=="));
    assert_eq!(super::read::signatures(StatusCode::OK, &headers), Ok(("0x01".into(), "AQ==".into())));

    let (feed, writers) = Feed::new(&[section(1), section(2)], DEPLOYMENT, Arc::new(TestClock::at(NOW as i64)), None);
    writers[0].record(unavailable.map(|_| status(NOW)), NOW);
    writers[1].record(unsigned.map(|_| status(NOW)), NOW);
    let view = feed.view();
    let Health::Silent { reason } = &view.watchers[0].health else { panic!("silent") };
    assert!(reason.ends_with("it answered 503 Service Unavailable"), "{reason}");
    assert!(matches!(view.watchers[1].health, Health::Unverified { .. }));
}
