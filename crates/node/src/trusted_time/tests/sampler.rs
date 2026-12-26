//! The trusted time task's rounds: queries, back-off, and the alerts they raise.

use super::*;
use crate::trusted_time::gate;

/// Long enough for a loopback reply on a busy runner.
const WAIT: Duration = Duration::from_secs(5);

#[tokio::test]
async fn a_query_verifies_the_reply_and_bounds_true_time_when_it_arrives() {
    let clock = Arc::new(TestClock::default());
    let server = FakeServer::start(1, VERSION_DRAFT, 2, clock.clone()).await;
    let reply = query(&server.address, &server.key, clock.as_ref(), WAIT).await.unwrap();
    // The midpoint is whole seconds and the test clock stands still, so the reply spans exactly
    // the radius either side of the second true time falls in.
    let second_ms = clock.true_ms() / 1000 * 1000;
    assert_eq!((reply.earliest_ms, reply.latest_ms), (second_ms - 2_000, second_ms + 2_000));
}

#[tokio::test]
async fn a_query_refuses_a_reply_signed_by_another_key() {
    let clock = Arc::new(TestClock::default());
    let server = FakeServer::start(1, VERSION_1, 2, clock.clone()).await;
    let other = TestServer::new(2, VERSION_1).public_key();
    let err = query(&server.address, &other, clock.as_ref(), WAIT).await.unwrap_err();
    assert!(format!("{err:#}").contains("delegation not signed"), "{err:#}");
}

#[tokio::test]
async fn a_query_to_an_address_without_a_port_fails_to_resolve() {
    let clock = TestClock::default();
    let key = TestServer::new(1, VERSION_1).public_key();
    let err = query("127.0.0.1", &key, &clock, WAIT).await.unwrap_err();
    assert!(format!("{err:#}").contains("resolving 127.0.0.1"), "{err:#}");
}

#[tokio::test]
async fn a_query_falls_back_past_an_address_that_fails_or_stays_silent() {
    let clock = Arc::new(TestClock::default());
    let good = FakeServer::start(1, VERSION_1, 2, clock.clone()).await;
    let silent = FakeServer::start(1, VERSION_1, 2, clock.clone()).await;
    silent.answering.store(false, Ordering::SeqCst);
    let closed: SocketAddr = closed_port().await.parse().unwrap();
    let [good_at, silent_at] = [&good, &silent].map(|s| s.address.parse::<SocketAddr>().unwrap());
    let soon = || TokioInstant::now() + Duration::from_millis(600);
    let reply = query_addresses(&[closed, silent_at, good_at], &good.key, clock.as_ref(), soon()).await;
    assert!(reply.is_ok(), "{reply:?}");

    let err = query_addresses(&[closed, silent_at], &good.key, clock.as_ref(), soon()).await.unwrap_err();
    assert!(format!("{err:#}").contains(&format!("{silent_at}: no reply within")), "{err:#}");
    assert!(format!("{err:#}").contains(&closed.to_string()), "{err:#}");
    assert!(query_addresses(&[], &good.key, clock.as_ref(), soon()).await.is_err());
}

#[tokio::test]
async fn however_many_addresses_stay_silent_after_a_slow_lookup_a_query_ends_by_its_deadline() {
    let clock = Arc::new(TestClock::default());
    let good = FakeServer::start(1, VERSION_1, 2, clock.clone()).await;
    let mut quiet_servers = Vec::new();
    for _ in 0..3 {
        let server = FakeServer::start(1, VERSION_1, 2, clock.clone()).await;
        server.answering.store(false, Ordering::SeqCst);
        quiet_servers.push(server);
    }
    let silent: Vec<SocketAddr> = quiet_servers.iter().map(|s| s.address.parse().unwrap()).collect();
    let good_at: SocketAddr = good.address.parse().unwrap();
    for quiet in 0..=silent.len() {
        let peers: Vec<SocketAddr> = silent[..quiet].iter().copied().chain([good_at]).collect();
        // A third of the budget is gone, as after a slow lookup.
        let deadline = TokioInstant::now() + Duration::from_millis(450);
        tokio::time::sleep(Duration::from_millis(150)).await;
        let reply = query_addresses(&peers, &good.key, clock.as_ref(), deadline).await;
        assert!(reply.is_ok(), "{quiet} silent first: {reply:?}");
        assert!(TokioInstant::now() <= deadline, "{quiet} silent first: answered after the deadline");
    }
    // With every address silent, the query gives up by its deadline.
    let deadline = TokioInstant::now() + Duration::from_millis(300);
    assert!(query_addresses(&silent, &good.key, clock.as_ref(), deadline).await.is_err());
    assert!(TokioInstant::now() <= deadline + Duration::from_millis(50));
}

#[test]
fn a_single_failed_query_neither_alerts_nor_logs_a_recovery() {
    let (logs, _guard) = Logs::capture();
    let key = TestServer::new(1, VERSION_1).public_key();
    let mut server =
        Server::new(RoughtimeServer { name: "greasy".into(), address: "127.0.0.1:1".into(), public_key: key });
    server.failed(Instant::now(), Duration::from_secs(40), &anyhow!("bad signature"));
    server.answered();
    assert_eq!((logs.warnings("roughtime_server_failing"), logs.count("answering again")), (0, 0));
    assert_eq!((server.failures, server.retry_at), (0, None));
}

#[tokio::test]
async fn a_failing_server_is_backed_off_alerted_once_on_its_third_failure_and_welcomed_back() {
    let (logs, _guard) = Logs::capture();
    let (test_clock, clock) = clocks();
    let good = FakeServer::start(1, VERSION_1, 2, test_clock.clone()).await;
    let silent = FakeServer::start(2, VERSION_1, 2, test_clock.clone()).await;
    silent.answering.store(false, Ordering::SeqCst);
    let mut sampler = sampler(&[&good, &silent], Duration::from_millis(200));

    assert_eq!(sampler.query(&clock).await.unwrap().len(), 1);
    assert_eq!((sampler.servers[0].failures, sampler.servers[1].failures), (0, 1));
    // Backing off: the next round does not ask the silent server.
    sampler.query(&clock).await.unwrap();
    assert_eq!(silent.requests.load(Ordering::SeqCst), 1);

    // A failure or two is normal; the third in a row alerts, once.
    let mut alerts = Vec::new();
    for _ in 0..3 {
        test_clock.advance(sampler.max_retry);
        sampler.query(&clock).await.unwrap();
        alerts.push(logs.warnings("roughtime_server_failing"));
    }
    assert_eq!((sampler.servers[1].failures, alerts), (4, vec![0, 1, 1]));
    // The back-off stops growing at the cap, which leaves a 10s round, the next round's share of a second
    // and a 200ms wait within the grace.
    assert_eq!(sampler.max_retry, Duration::from_millis(48_800));
    while sampler.servers[1].failures < 12 {
        test_clock.advance(sampler.max_retry);
        sampler.query(&clock).await.unwrap();
    }
    assert_eq!(sampler.servers[1].retry_at, Some(clock.instant() + sampler.max_retry));

    silent.answering.store(true, Ordering::SeqCst);
    test_clock.advance(sampler.max_retry);
    assert_eq!(sampler.query(&clock).await.unwrap().len(), 2);
    assert_eq!((sampler.servers[1].failures, sampler.servers[1].retry_at), (0, None));
    assert_eq!(logs.count("roughtime server answering again"), 1);
}

#[tokio::test]
async fn rounds_warn_once_per_outage_and_log_when_samples_return() {
    let (logs, _guard) = Logs::capture();
    let (test_clock, clock) = clocks();
    let servers = honest_servers(&test_clock).await;
    let mut sampler = sampler(&servers.each_ref(), WAIT);
    assert!(sampler.round(&clock).await.unwrap().is_some());

    for outage in 1..=2 {
        servers.iter().for_each(|s| s.garbled.store(true, Ordering::SeqCst));
        for _ in 0..3 {
            assert!(sampler.round(&clock).await.unwrap().is_none());
            test_clock.advance(sampler.max_retry);
        }
        assert_eq!(logs.warnings("trusted_time_no_sample"), outage);
        servers.iter().for_each(|s| s.garbled.store(false, Ordering::SeqCst));
        assert!(sampler.round(&clock).await.unwrap().is_some());
        assert_eq!(logs.count("trusted time sample restored"), outage);
    }
}

#[tokio::test]
async fn a_server_signing_a_time_outside_the_agreement_is_warned_about_once() {
    let (logs, _guard) = Logs::capture();
    let (test_clock, clock) = clocks();
    let servers = honest_servers(&test_clock).await;
    let mut sampler = sampler(&servers.each_ref(), WAIT);
    servers[2].lie_ms.store(30_000, Ordering::SeqCst);
    for _ in 0..2 {
        let sample = sampler.round(&clock).await.unwrap().expect("two honest servers agree");
        assert!(sample.latest_ms < test_clock.true_ms() + 10_000, "{sample:?}");
    }
    let liar = format!("alert=\"roughtime_server_disagrees\" server={}", servers[2].address);
    assert_eq!((logs.warnings("roughtime_server_disagrees"), logs.count(&liar)), (1, 1));

    servers[2].lie_ms.store(0, Ordering::SeqCst);
    sampler.round(&clock).await.unwrap().expect("all three agree");
    assert_eq!(logs.count("roughtime server agrees again"), 1);
}

#[tokio::test]
async fn with_a_server_failing_two_replies_sharing_no_instant_make_no_sample() {
    let (logs, _guard) = Logs::capture();
    let (test_clock, clock) = clocks();
    let servers = honest_servers(&test_clock).await;
    let mut sampler = sampler(&servers.each_ref(), WAIT);
    // With one server failing, the other two, three seconds apart, share no instant.
    servers[2].garbled.store(true, Ordering::SeqCst);
    servers[1].lie_ms.store(3_000, Ordering::SeqCst);
    assert!(sampler.round(&clock).await.unwrap().is_none());
    assert_eq!(logs.warnings("trusted_time_no_sample"), 1);
    assert_eq!(logs.count("no two replies agree on an instant"), 1);

    servers[1].lie_ms.store(0, Ordering::SeqCst);
    assert!(sampler.round(&clock).await.unwrap().is_some());
}

/// A round's replies, signed at one true time and read back after the clock has moved on, place true time
/// across the move too. A sample that wide, within the drift bound itself, refuses a clock a few milliseconds
/// from true time whenever true time lies at its late end, so the sampler counts only samples that a clock
/// within a second of true time passes. At the narrowest bound a node takes, that still counts a round of
/// replies with a second's radius that took a second.
#[test]
fn a_round_counts_only_a_sample_a_clock_within_a_second_of_true_time_passes() {
    let drift_ms = floor_millis(MIN_MAX_DRIFT);
    let max_width_ms = sampler(&[], MIN_MAX_DRIFT).max_width_ms;
    assert_eq!(max_width_ms, drift_ms - 1_000);
    // Signed in second `m` with radii of one, one and two seconds, and read back `back` later.
    let (signed_s, at) = (1_796_000_000, Instant::now());
    let replies = |back: Duration| {
        [1, 1, 2].map(|radius_s| Reply::new(Reading { midpoint_s: signed_s, radius_s, version: VERSION_1 }, back, at))
    };
    let m = signed_s as Millis * 1_000;
    let moved = replies(Duration::from_millis(1_998)).map(Result::unwrap);
    let sample = agree(&moved, 3, drift_ms).expect("within the drift bound itself");
    assert_eq!((sample.earliest_ms, sample.latest_ms), (m - 1_000, m + 2_998));
    // Signed at the end of its second, true time is now at the sample's late end, where a clock 5ms ahead of
    // it is beyond the drift bound of the sample's earliest time.
    let true_ms = m + 999 + 1_998;
    assert!(gate::check_sample(&sample, drift_ms, true_ms + 5, true_ms + 5, at).is_some());
    let err = agree(&moved, 3, max_width_ms).unwrap_err();
    assert!(format!("{err:#}").contains("within 3998ms, wider than the 3000ms bound"), "{err:#}");
    // As wide as the sampler counts, from a round that took a second: a clock a second either side of any time
    // the sample allows passes it.
    let sample = agree(&replies(Duration::from_secs(1)).map(Result::unwrap), 3, max_width_ms).expect("counted");
    assert_eq!(sample.latest_ms - sample.earliest_ms, max_width_ms);
    for clock_ms in [sample.earliest_ms - 1_000, sample.latest_ms + 1_000] {
        assert!(gate::check_sample(&sample, drift_ms, clock_ms, clock_ms, at).is_none(), "{clock_ms}");
    }
}

/// The race itself, through the servers: the host's clock moves while every reply of a round is on its way
/// back, and the round makes no sample rather than one a clock reading true time could fail. The next round,
/// which nothing overtakes, makes one.
#[tokio::test]
async fn a_round_the_clock_overtakes_on_its_way_back_makes_no_sample() {
    let (logs, _guard) = Logs::capture();
    let (test_clock, clock) = clocks();
    let servers = honest_servers(&test_clock).await;
    let mut sampler = sampler(&servers.each_ref(), MIN_MAX_DRIFT);
    servers.iter().for_each(|s| s.held_ms.store(500, Ordering::SeqCst));
    let moved = async {
        // Fired before any held reply goes back, so the move falls between each request and its reply.
        tokio::time::sleep(Duration::from_millis(100)).await;
        test_clock.advance(Duration::from_millis(1_998));
    };
    let (round, ()) = tokio::join!(sampler.round(&clock), moved);
    assert_eq!(round.unwrap(), None);
    assert_eq!(logs.count("within 3998ms, wider than the 3000ms bound"), 1);

    servers.iter().for_each(|s| s.held_ms.store(0, Ordering::SeqCst));
    let sample = sampler.round(&clock).await.unwrap().expect("a round nothing overtakes");
    assert_eq!(sample.latest_ms - sample.earliest_ms, 2_000);
}

#[test]
fn each_round_waits_for_its_share_of_a_second_and_any_twenty_rounds_leave_no_gap_over_100ms() {
    for round in (0..1_000).chain([999_999_999, 1_000_000_000, u64::MAX]) {
        let share_ms = share_wait_ms(round, 0) as Millis;
        for now_ms in [1_796_000_000_000, 1_796_000_000_999, -1_500, 0] {
            let wait = share_wait_ms(round, now_ms);
            assert!(wait < 1_000, "{round} {now_ms}: {wait}");
            assert_eq!((now_ms + wait as Millis).rem_euclid(1_000), share_ms, "{round} {now_ms}");
        }
    }
    for first in [0, 1_000, 123_456_789, 999_999_990, u64::MAX - 19] {
        let mut shares: Vec<u64> = (0..20).map(|i| share_wait_ms(first.wrapping_add(i), 0)).collect();
        shares.sort_unstable();
        let gaps = shares.windows(2).map(|w| w[1] - w[0]).chain([shares[0] + 1_000 - shares[19]]);
        let widest = gaps.max().unwrap();
        assert!(widest <= 100, "from round {first}: {shares:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_round_starts_at_its_share_of_a_second_before_it_is_due_or_within_a_second_when_called_late() {
    // The wall clock stands still at 123ms into a second, so each round waits for its share from there.
    let clock = TestClock::at(1_796_000_000_123);
    let every = Duration::from_secs(10);
    let waited = |from: TokioInstant| (TokioInstant::now() - from).as_millis() as u64;
    for round in 1..=5 {
        let due = TokioInstant::now() + every;
        start_round(round, due, every, &clock).await;
        let early = due.saturating_duration_since(TokioInstant::now());
        assert!(early > Duration::ZERO && early <= ROUND_LEAD, "round {round}: {early:?} early");
        let share = share_wait_ms(round, clock.now_ms());
        assert!(waited(due - ROUND_LEAD).abs_diff(share) <= 1, "round {round}: not at its share");
    }
    // Called after it was due, as after a round a silent server held, a round still waits for its share,
    // so a host delaying replies cannot hold the rounds at one share of a second.
    for round in 6..=10 {
        let called = TokioInstant::now();
        start_round(round, called - Duration::from_secs(5), every, &clock).await;
        let share = share_wait_ms(round, clock.now_ms());
        assert!(waited(called).abs_diff(share) <= 1, "round {round}: waited {}ms for {share}", waited(called));
    }
    // Rounds under a second apart start no later than due.
    let due = TokioInstant::now() + Duration::from_millis(20);
    start_round(11, due, Duration::from_millis(20), &clock).await;
    assert!(TokioInstant::now() <= due);
}

// ── Helpers ──

/// A test clock, and the same clock as the task reads it.
fn clocks() -> (Arc<TestClock>, Arc<dyn Clock>) {
    let clock = Arc::new(TestClock::default());
    (clock.clone(), clock)
}

/// A sampler over `servers` that waits up to `wait` for each reply, which is also its drift
/// bound, sampling every 10 seconds.
fn sampler(servers: &[&FakeServer], wait: Duration) -> Sampler {
    let servers = servers.iter().map(|s| server_config(s)).collect();
    Sampler::new(TimeSection { max_drift: wait, interval: Duration::from_secs(10), servers })
}
