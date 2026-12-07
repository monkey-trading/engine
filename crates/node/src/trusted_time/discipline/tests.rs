use std::ops::Range;
use std::sync::Mutex;

use super::*;
use crate::clock::test_clock::TestClock;
use crate::roughtime::{Reading, VERSION_1};
use crate::trusted_time::tests::logs::Logs;
use crate::trusted_time::{ROUND_LEAD, Reply, agree, share_wait_ms};

/// The drift bound the release configs set.
const MAX_DRIFT: Duration = Duration::from_secs(15);
/// The radius the release configs' servers sign, and a round trip to them.
const RADIUS_MS: Millis = 3_000;
const ROUND_TRIP_MS: Millis = 40;
/// How fast the staging guests' clocks ran, in parts per million.
const GUEST_FAST_PPM: i64 = 2_000;
/// True time between rounds ten seconds apart on a clock running `GUEST_FAST_PPM` fast.
const ROUND_TRUE_MS: u64 = 9_980;
/// Rounds ten seconds apart in an hour, and in half an hour.
const HOUR: u64 = 360;
const HALF_HOUR: u64 = HOUR / 2;
/// Where in a second true time is when each deterministic run starts.
const START_SHARES_MS: [Millis; 5] = [1, 123, 500, 777, 999];
/// Servers of the radii the release configs' servers sign, in seconds, each with its round trip in
/// milliseconds, fastest first.
const MIXED_SERVERS: [(u32, Millis); 3] = [(3, 20), (5, 40), (3, 70)];
/// How close to true time the clock settles: well inside the second the samples are good to.
const SETTLED_MS: Millis = 50;

#[test]
fn before_any_sample_the_clock_reads_the_host_and_the_first_sets_it_half_a_second_past_the_midpoint() {
    let (host, clock) = clocks(0);
    host.skew(-3_000);
    assert_eq!(clock.now_ms(), host.now_ms(), "the host's clock before any sample");
    let sample = Sample { at: host.instant(), earliest_ms: 10_000_000, latest_ms: 10_006_040 };
    clock.sampled(&sample);
    assert_eq!(clock.now_ms(), 10_003_520);
    host.advance(Duration::from_millis(250));
    assert_eq!(clock.now_ms(), 10_003_770, "it runs on with monotonic time");
}

#[test]
fn a_guest_started_3s_slow_and_running_fast_keeps_within_600ms_of_true_time() {
    let (host, clock) = clocks(GUEST_FAST_PPM);
    host.skew(-3_000);
    let mut last = clock.now_ms();
    for round in 0..720 {
        let sample = honest_sample(&host, 0);
        clock.sampled(&sample);
        for _ in 0..10 {
            let (ms, at) = (clock.now_ms(), host.instant());
            let error = ms - host.true_ms();
            assert!(error.abs() <= 600, "round {round}: {error}ms from true time");
            let (earliest, latest) = moved_on(&sample, at);
            assert!((earliest..=latest).contains(&ms), "round {round}: outside the sample's bounds");
            assert!(ms >= last, "round {round}: the clock ran backwards");
            last = ms;
            host.advance(Duration::from_millis(ROUND_TRUE_MS / 10));
        }
    }
    let rate_ppm = line(&clock).rate_ppb / 1_000;
    assert!((-2_100..=-1_900).contains(&rate_ppm), "the rate is the guest's: {rate_ppm}ppm");
    assert!(host.now_ms() - host.true_ms() > 10_000, "the host's clock ran ahead regardless");
}

#[test]
fn a_sample_beyond_the_drift_bound_moves_nothing_and_one_within_it_slews_without_a_step() {
    let (host, clock) = clocks(0);
    clock.sampled(&honest_sample(&host, 0));
    host.advance(Duration::from_secs(10));
    let kept = || {
        let discipline = clock.discipline.borrow();
        (discipline.line, discipline.points.len())
    };
    let before = kept();
    clock.sampled(&honest_sample(&host, 20_000));
    assert_eq!(kept(), before, "a refused sample moved it");

    // Ten seconds ahead, within the bound: the clock slews towards it at the fastest slew, no faster.
    host.advance(Duration::from_secs(10));
    let from = clock.now_ms();
    clock.sampled(&honest_sample(&host, 10_000));
    assert!(clock.now_ms() - from <= 1, "a correction stepped the clock");
    host.advance(Duration::from_secs(10));
    let moved = clock.now_ms() - from;
    assert!((10_020..=10_026).contains(&moved), "{moved}ms in 10s at the fastest slew");
}

#[test]
fn after_a_gap_longer_than_the_grace_a_sample_within_the_bound_sets_the_clock_and_keeps_its_rate() {
    let (host, clock) = clocks(GUEST_FAST_PPM);
    // Half an hour of rounds, over which the whole seconds' rounding averages out of the fit.
    for _ in 0..180 {
        clock.sampled(&honest_sample(&host, 0));
        host.advance(Duration::from_millis(ROUND_TRUE_MS));
    }
    let rate_ppb = line(&clock).rate_ppb;
    assert!(rate_ppb < -1_000_000, "a rate is fitted: {rate_ppb}");
    // Fifty minutes with no sample, as between a member's hourly samples: the fitted rate carries the
    // clock across, and the next sample sets it at once, not slewed, with the rate kept.
    host.advance(Duration::from_secs(3_000));
    assert!((clock.now_ms() - host.true_ms()).abs() <= 1_000, "the fitted rate carried the clock");
    clock.sampled(&honest_sample(&host, 0));
    let error = clock.now_ms() - host.true_ms();
    assert!(error.abs() <= 600, "{error}");
    assert!(line(&clock).rate_ppb < -1_500_000, "the rate is kept across the gap: {}", line(&clock).rate_ppb);
    assert_eq!((line(&clock).at, line(&clock).slew_ppb), (host.instant(), 0), "set, not slewed");
}

#[test]
fn after_an_honest_outage_of_hours_the_first_sample_sets_the_clock_without_a_restart() {
    // A guest clock running 0.2% fast with no rate fitted yet: six hours on its own put it 43s ahead,
    // past the 15s drift bound but within what the rate bound explains over the gap.
    let (host, clock) = clocks(GUEST_FAST_PPM);
    clock.sampled(&honest_sample(&host, 0));
    host.advance(Duration::from_secs(6 * 3_600));
    assert!(clock.now_ms() - host.true_ms() > 40_000, "the projection ran ahead");
    clock.sampled(&honest_sample(&host, 0));
    let error = clock.now_ms() - host.true_ms();
    assert!(error.abs() <= 600, "{error}");
}

#[test]
fn after_a_gap_a_sample_within_the_drift_bound_plus_the_gaps_drift_sets_the_clock_and_one_beyond_halts() {
    // Three hours without a sample widen the 15s bound by 1.25% of them, 135s, to 150s.
    let gap = Duration::from_secs(3 * 3_600);
    let (host, within) = clocks(0);
    within.sampled(&honest_sample(&host, 0));
    host.advance(gap);
    within.sampled(&honest_sample(&host, 145_000));
    let error = within.now_ms() - host.true_ms();
    assert!((144_400..=145_600).contains(&error), "set within the widened bound: {error}");

    let (logs, _guard) = Logs::capture();
    let (host, beyond) = clocks(0);
    beyond.sampled(&honest_sample(&host, 0));
    host.advance(gap);
    let before = line(&beyond);
    let sample = honest_sample(&host, 160_000);
    beyond.sampled(&sample);
    assert_eq!(line(&beyond), before, "a sample beyond the widened bound moved the clock");
    // The gate, fed the same sample, halts on the clock with `clock_drift`.
    let mut gate = crate::trusted_time::TimeGate::new(MAX_DRIFT, host.instant());
    gate.update(sample);
    let ms = beyond.now_ms();
    assert!(!gate.admit(ms, ms, host.instant()));
    assert_eq!(logs.critical("clock_drift"), 1);
}

#[test]
fn the_wall_clock_is_set_when_more_than_100ms_off_between_samples_too_and_a_failure_is_alerted_once() {
    let (logs, _guard) = Logs::capture();
    let host = Arc::new(TestClock::default());
    let set: Arc<Mutex<Vec<Millis>>> = Arc::default();
    let (fails, recorded) = (Arc::new(AtomicBool::new(false)), set.clone());
    let failing = fails.clone();
    let clock = DisciplinedClock::new(host.clone(), MAX_DRIFT).keeping_wall(Box::new(move |ms| {
        recorded.lock().unwrap().push(ms);
        if failing.load(Ordering::SeqCst) { anyhow::bail!("refused") } else { Ok(()) }
    }));
    let sets = || set.lock().unwrap().clone();
    // Nothing is set before a sample has set the clock.
    host.skew(-3_000);
    clock.keep_wall_now();
    assert!(sets().is_empty(), "the wall clock was set before a sample");
    // The first sample finds the wall clock three seconds slow and sets it.
    clock.sampled(&honest_sample(&host, 0));
    assert_eq!(sets(), [clock.now_ms()]);
    // Within 100ms of the clock it is left alone.
    host.skew(clock_offset(&host, &clock) - 50);
    clock.keep_wall_now();
    assert_eq!(sets().len(), 1, "a wall clock within 100ms was set");
    // Between samples, a wall clock gone three seconds slow is set again.
    host.skew(-3_000);
    host.advance(Duration::from_secs(10));
    clock.keep_wall_now();
    assert_eq!(sets().len(), 2);
    assert_eq!(sets()[1], clock.now_ms());
    // Setting fails: alerted once however often, and resolved once it succeeds.
    fails.store(true, Ordering::SeqCst);
    for _ in 0..3 {
        host.advance(Duration::from_secs(10));
        clock.sampled(&honest_sample(&host, 0));
    }
    assert_eq!(logs.warnings("wall_clock_unset"), 1);
    fails.store(false, Ordering::SeqCst);
    host.advance(Duration::from_secs(10));
    clock.keep_wall_now();
    assert_eq!(logs.count("alert_resolved=\"wall_clock_unset\""), 1);
    assert_eq!(sets().len(), 6);
}

#[test]
fn refused_samples_keep_the_gap_from_opening() {
    let (host, clock) = clocks(0);
    clock.sampled(&honest_sample(&host, 0));
    for _ in 0..12 {
        host.advance(Duration::from_secs(10));
        clock.sampled(&honest_sample(&host, 60_000));
    }
    let error = clock.now_ms() - host.true_ms();
    assert!(error.abs() <= 1_000, "a stream of refused samples set the clock: {error}");
}

#[test]
fn a_sample_no_newer_than_one_seen_is_passed_over() {
    let (host, clock) = clocks(0);
    let first = honest_sample(&host, 0);
    clock.sampled(&first);
    let set = clock.now_ms();
    clock.sampled(&Sample { earliest_ms: first.earliest_ms + 5_000, latest_ms: first.latest_ms + 5_000, ..first });
    assert_eq!(clock.now_ms(), set);
}

#[test]
fn whatever_the_samples_the_clock_never_runs_backwards_nor_faster_or_slower_than_the_bounds() {
    let (host, clock) = clocks(0);
    let mut seed = 0x2545_f491_u64;
    clock.sampled(&honest_sample(&host, 0));
    let mut last = (clock.now_ms(), host.instant());
    for round in 0..2_000 {
        // Samples up to 14s either side of true time, all within the bound of a clock near it.
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        let lie = (seed >> 33) as Millis % 28_000 - 14_000;
        clock.sampled(&honest_sample(&host, lie));
        for _ in 0..4 {
            host.advance(Duration::from_millis(2_500));
            let (ms, at) = (clock.now_ms(), host.instant());
            let elapsed = at.duration_since(last.1).as_millis() as Millis;
            // The rate's and the slew's bounds, and a millisecond's rounding at each end.
            let bound = elapsed * 75 / 10_000 + 2;
            assert!(ms >= last.0, "round {round}: backwards");
            assert!((ms - last.0 - elapsed).abs() <= bound, "round {round}: {}ms in {elapsed}ms", ms - last.0);
            last = (ms, at);
        }
    }
}

#[test]
fn second_rounded_samples_on_a_guest_running_fast_settle_within_50ms_instead_of_cycling() {
    // Staging's rounds, ten seconds of a guest clock running 0.2% fast apart, each at a share of a second
    // 20ms below the last's: slewing to each sample's midpoint, the clock chased the rounding between
    // -70ms and +400ms every eight minutes.
    for start in START_SHARES_MS {
        let (host, clock) = clocks_from(start, GUEST_FAST_PPM);
        let errors = errors(&host, &clock, 0..3 * HOUR, |round| {
            if round > 0 {
                host.advance(Duration::from_millis(ROUND_TRUE_MS));
            }
            honest_sample(&host, 0)
        });
        let worst = worst(&errors[HOUR as usize..]);
        assert!(worst <= SETTLED_MS, "started {start}ms into a second: {worst}ms from true time after an hour");
    }
}

#[test]
fn rounds_started_across_the_second_settle_a_guest_on_true_rate_within_50ms_in_half_an_hour() {
    // Rounds at one share of a second leave the clock wherever the first sample put it in its second.
    for start in START_SHARES_MS {
        let (host, clock) = clocks_from(start, 0);
        let errors = errors(&host, &clock, 0..HOUR, |round| {
            across_the_second(&host, &clock, round);
            honest_sample(&host, 0)
        });
        let worst = worst(&errors[HALF_HOUR as usize..]);
        assert!(worst <= SETTLED_MS, "started {start}ms into a second: {worst}ms from true time");
    }
}

#[test]
fn samples_agreed_from_servers_of_mixed_radii_settle_within_50ms_in_half_an_hour() {
    // Radii of three and five seconds, round trips of 20 to 70ms, and every fifth round one server silent,
    // so the agreed sample's middle moves with the servers that answer and the second each signs.
    for start in START_SHARES_MS {
        let (host, clock) = clocks_from(start, GUEST_FAST_PPM);
        let errors = errors(&host, &clock, 0..2 * HOUR, |round| {
            across_the_second(&host, &clock, round);
            mixed_sample(&host, (round % 5 == 4).then_some((round / 5 % 3) as usize))
        });
        let worst = worst(&errors[HALF_HOUR as usize..]);
        assert!(worst <= SETTLED_MS, "started {start}ms into a second: {worst}ms from true time");
    }
}

#[test]
fn after_a_gap_the_clock_set_afresh_settles_within_50ms_again_in_ten_minutes() {
    for start in START_SHARES_MS {
        let (host, clock) = clocks_from(start, GUEST_FAST_PPM);
        let next = |round| {
            across_the_second(&host, &clock, round);
            honest_sample(&host, 0)
        };
        errors(&host, &clock, 0..2 * HOUR, next);
        // Twenty minutes with no sample: the next sets the clock half a second past its midpoint.
        host.advance(Duration::from_secs(20 * 60));
        let set = errors(&host, &clock, 2 * HOUR..2 * HOUR + 1, next);
        assert_eq!((line(&clock).at, line(&clock).slew_ppb), (host.instant(), 0), "set, not slewed");
        assert!(set[0] <= 600, "started {start}ms into a second: set {}ms from true time", set[0]);
        let errors = errors(&host, &clock, 2 * HOUR + 1..2 * HOUR + HOUR / 3, next);
        let worst = worst(&errors[HOUR as usize / 6..]);
        assert!(worst <= SETTLED_MS, "started {start}ms into a second: {worst}ms from true time");
    }
}

#[test]
fn a_settled_clock_moves_not_for_a_sample_beyond_the_drift_bound_and_the_gate_halts_on_it() {
    let (logs, _guard) = Logs::capture();
    let (host, clock) = clocks_from(START_SHARES_MS[1], GUEST_FAST_PPM);
    let errors = errors(&host, &clock, 0..HOUR, |round| {
        across_the_second(&host, &clock, round);
        honest_sample(&host, 0)
    });
    assert!(worst(&errors[HALF_HOUR as usize..]) <= SETTLED_MS);
    host.advance(Duration::from_secs(10));
    let before = (line(&clock), clock.discipline.borrow().points.len());
    let sample = honest_sample(&host, 20_000);
    clock.sampled(&sample);
    assert_eq!((line(&clock), clock.discipline.borrow().points.len()), before, "a refused sample moved it");
    let mut gate = crate::trusted_time::TimeGate::new(MAX_DRIFT, host.instant());
    gate.update(sample);
    let ms = clock.now_ms();
    assert!(!gate.admit(ms, ms, host.instant()));
    assert_eq!(logs.critical("clock_drift"), 1);
}

// ── Helpers ──

/// A test clock running `fast_ppm` fast, and a clock disciplined over it by `MAX_DRIFT`.
fn clocks(fast_ppm: i64) -> (Arc<TestClock>, DisciplinedClock) {
    let host = Arc::new(TestClock::running_fast(fast_ppm));
    let clock = DisciplinedClock::new(host.clone(), MAX_DRIFT);
    (host, clock)
}

/// `clocks`, with true time starting `share_ms` into a second.
fn clocks_from(share_ms: Millis, fast_ppm: i64) -> (Arc<TestClock>, DisciplinedClock) {
    let host = Arc::new(TestClock::running_fast_from(1_796_000_000_000 + share_ms, fast_ppm));
    let clock = DisciplinedClock::new(host.clone(), MAX_DRIFT);
    (host, clock)
}

/// Feeds `clock` the sample `next` takes for each of `rounds`, and returns for each the larger of the
/// clock's distances from true time just before and just after taking it: its course runs straight
/// between samples.
fn errors(
    host: &TestClock,
    clock: &DisciplinedClock,
    rounds: Range<u64>,
    mut next: impl FnMut(u64) -> Sample,
) -> Vec<Millis> {
    rounds
        .map(|round| {
            let sample = next(round);
            let before = (clock.now_ms() - host.true_ms()).abs();
            clock.sampled(&sample);
            before.max((clock.now_ms() - host.true_ms()).abs())
        })
        .collect()
}

/// The largest of `errors`.
fn worst(errors: &[Millis]) -> Millis {
    errors.iter().copied().max().unwrap_or(0)
}

/// Moves `host` on to where the trusted time task starts round `round`, ten seconds after the last: a
/// second before it is due, and then to the round's share of a second on `clock`.
fn across_the_second(host: &TestClock, clock: &DisciplinedClock, round: u64) {
    if round > 0 {
        host.advance(Duration::from_secs(10) - ROUND_LEAD);
        host.advance(Duration::from_millis(share_wait_ms(round, clock.now_ms())));
    }
}

/// A round of replies from `MIXED_SERVERS` but the one `silent`, each signing true time in whole seconds
/// rounded down halfway through its round trip, agreed as the trusted time task agrees them.
fn mixed_sample(host: &TestClock, silent: Option<usize>) -> Sample {
    let sent_ms = host.true_ms();
    let replies: Vec<Reply> = MIXED_SERVERS
        .iter()
        .enumerate()
        .filter(|(i, _)| silent != Some(*i))
        .map(|(_, &(radius_s, round_trip_ms))| {
            host.advance(Duration::from_millis((sent_ms + round_trip_ms - host.true_ms()) as u64));
            let midpoint_s = ((sent_ms + round_trip_ms / 2) / 1_000) as u64;
            let reading = Reading { midpoint_s, radius_s, version: VERSION_1 };
            Reply::new(reading, Duration::from_millis(round_trip_ms as u64), host.instant()).unwrap()
        })
        .collect();
    agree(&replies, MIXED_SERVERS.len(), floor_millis(MAX_DRIFT)).expect("the servers agree")
}

/// A sample taken now from servers signing true time, plus `lie_ms`, in whole seconds rounded down, as
/// the release configs' servers do.
fn honest_sample(host: &TestClock, lie_ms: Millis) -> Sample {
    let signed = host.true_ms() + lie_ms - ROUND_TRIP_MS / 2;
    let midpoint = signed.div_euclid(1_000) * 1_000;
    Sample { at: host.instant(), earliest_ms: midpoint - RADIUS_MS, latest_ms: midpoint + RADIUS_MS + ROUND_TRIP_MS }
}

/// `sample`'s bounds on true time moved on to monotonic time `at`, on a monotonic clock up to 0.3% fast.
fn moved_on(sample: &Sample, at: Instant) -> (Millis, Millis) {
    let since = at.duration_since(sample.at).as_millis() as Millis;
    (sample.earliest_ms + since - since * 3 / 1_000 - 1, sample.latest_ms + since)
}

/// The skew at which `host`'s wall clock reads what `clock` does.
fn clock_offset(host: &TestClock, clock: &DisciplinedClock) -> Millis {
    clock.now_ms() - host.true_ms()
}

/// The clock's course.
fn line(clock: &DisciplinedClock) -> Line {
    clock.discipline.borrow().line.expect("a sample was taken")
}
