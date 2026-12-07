use std::sync::Mutex;
use std::sync::atomic::AtomicU64;

use super::*;
use crate::clock::test_clock::TestClock;
use crate::trusted_time::tests::logs::Logs;

mod agreement;

/// The drift bound the release configs set.
const MAX_DRIFT: Duration = Duration::from_secs(15);
/// The radius the release configs' servers sign, and a round trip to them.
const RADIUS_MS: Millis = 3_000;
const ROUND_TRIP_MS: Millis = 40;
/// How fast the staging guests' clocks ran, in parts per million.
const GUEST_FAST_PPM: i64 = 2_000;
/// True time between rounds ten seconds apart on a clock running `GUEST_FAST_PPM` fast.
const ROUND_TRUE_MS: u64 = 9_980;
/// Where in a second true time is when a test starts, and when each run of a sweep does: within 20 to
/// 79ms of a second's start a guest 0.2% fast once ran to the far edge of its samples' second.
const START_SHARE_MS: Millis = 123;
const START_SHARES_MS: [Millis; 8] = [1, 20, 50, 79, 123, 500, 777, 999];
/// How fast the swept guests' clocks run, in parts per million: at true time's rate, 0.2% fast and slow as
/// staging's ran fast, and as fast and as slow as they may with true time within `MAX_RATE_PPB` of their
/// rate.
const RATES_PPM: [i64; 5] = [0, 2_000, -2_000, 5_000, -4_975];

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
fn a_guest_started_3s_slow_at_one_share_of_a_second_keeps_within_600ms_of_true_time_whatever_its_start_and_rate() {
    // Rounds ten seconds of the guest's clock apart, at one share of a second, as before rounds started
    // across the second. A guest 0.5% off true time's rate drifts at twice the fastest slew until five
    // minutes of samples fit its rate, and is held to 600ms from then.
    for (start, fast_ppm) in START_SHARES_MS.into_iter().flat_map(|start| RATES_PPM.map(|ppm| (start, ppm))) {
        let (host, clock) = clocks_from(start, fast_ppm);
        host.skew(-3_000);
        let mut last = clock.now_ms();
        for round in 0..720 {
            let sample = honest_sample(&host, 0);
            clock.sampled(&sample);
            for _ in 0..10 {
                let (ms, at) = (clock.now_ms(), host.instant());
                let error = ms - host.true_ms();
                let bound = if fast_ppm.abs() <= GUEST_FAST_PPM || round >= 90 { 600 } else { 1_400 };
                assert!(error.abs() <= bound, "{start}ms, {fast_ppm}ppm, round {round}: {error}ms from true time");
                let (earliest, latest) = moved_on(&sample, at);
                assert!(
                    (earliest..=latest).contains(&ms),
                    "{start}ms, {fast_ppm}ppm, round {round}: outside the sample"
                );
                assert!(ms >= last, "{start}ms, {fast_ppm}ppm, round {round}: the clock ran backwards");
                last = ms;
                host.advance(Duration::from_millis(guest_to_true(1_000, fast_ppm)));
            }
        }
        // The rate is the guest's, as true time's departure from its monotonic time's.
        let rate_ppb = line(&clock).rate_ppb;
        let guest_ppb = -(i128::from(fast_ppm) * PPB) / (1_000_000 + i128::from(fast_ppm));
        assert!((rate_ppb - guest_ppb).abs() <= 100_000, "{start}ms, {fast_ppm}ppm: fitted {rate_ppb}ppb");
    }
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
    let host = Arc::new(TestClock::at(1_796_000_000_000 + START_SHARE_MS));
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
fn a_correction_starts_where_the_clock_reads_when_it_takes_effect_not_where_it_was_worked_out() {
    // Worked out on a copy at one reading of monotonic time, the correction replaces the discipline at a
    // later one, from where the course before it read then, so no reading after an earlier one precedes it.
    let host =
        Arc::new(Ticking(TestClock::running_fast_from(1_796_000_000_000 + START_SHARE_MS, 0), AtomicU64::new(0)));
    let clock = DisciplinedClock::new(host.clone(), MAX_DRIFT);
    clock.sampled(&honest_sample(&host.0, 0));
    host.0.advance(Duration::from_secs(10));
    let (before, read) = (line(&clock), host.instant());
    let ticks = host.1.load(Ordering::SeqCst);
    clock.sampled(&honest_sample(&host.0, 2_000));
    // A correction reads monotonic time once to be worked out, once to start, and twice after it starts, so
    // it starts at the second reading after `read`; one started where it was worked out would start at the
    // first. A reading added anywhere fails the count rather than letting that pass.
    assert_eq!(host.1.load(Ordering::SeqCst) - ticks, 4, "monotonic time read otherwise: recount the readings");
    let after = line(&clock);
    assert_ne!(after.slew_ppb, 0, "no correction");
    assert_eq!(after.at, read + Duration::from_millis(2), "it started where it was worked out");
    assert_eq!(after.ns, before.ns_at(after.at), "it started off the clock's course");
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

// ── Helpers ──

/// A test clock running `fast_ppm` fast, and a clock disciplined over it by `MAX_DRIFT`.
fn clocks(fast_ppm: i64) -> (Arc<TestClock>, DisciplinedClock) {
    clocks_from(START_SHARE_MS, fast_ppm)
}

/// `clocks`, with true time starting `share_ms` into a second.
fn clocks_from(share_ms: Millis, fast_ppm: i64) -> (Arc<TestClock>, DisciplinedClock) {
    let host = Arc::new(TestClock::running_fast_from(1_796_000_000_000 + share_ms, fast_ppm));
    let clock = DisciplinedClock::new(host.clone(), MAX_DRIFT);
    (host, clock)
}

/// The true time `ms` of a guest clock running `fast_ppm` fast take.
fn guest_to_true(ms: u64, fast_ppm: i64) -> u64 {
    (i128::from(ms) * 1_000_000 / (1_000_000 + i128::from(fast_ppm))) as u64
}

/// A sample taken now from servers signing true time, plus `lie_ms`, in whole seconds rounded down, as
/// the release configs' servers do.
fn honest_sample(host: &TestClock, lie_ms: Millis) -> Sample {
    let signed = host.true_ms() + lie_ms - ROUND_TRIP_MS / 2;
    let midpoint = signed.div_euclid(1_000) * 1_000;
    Sample { at: host.instant(), earliest_ms: midpoint - RADIUS_MS, latest_ms: midpoint + RADIUS_MS + ROUND_TRIP_MS }
}

/// `sample`'s bounds on true time moved on to monotonic time `at`, on a monotonic clock up to 0.6% fast or
/// slow.
fn moved_on(sample: &Sample, at: Instant) -> (Millis, Millis) {
    let since = at.duration_since(sample.at).as_millis() as Millis;
    (sample.earliest_ms + since - since * 6 / 1_000 - 1, sample.latest_ms + since + since * 6 / 1_000 + 1)
}

/// The skew at which `host`'s wall clock reads what `clock` does.
fn clock_offset(host: &TestClock, clock: &DisciplinedClock) -> Millis {
    clock.now_ms() - host.true_ms()
}

/// A test clock whose monotonic time moves on a millisecond each time it is read, as on a busy host.
struct Ticking(TestClock, AtomicU64);

impl Clock for Ticking {
    /// The test clock's wall clock.
    fn now_ms(&self) -> Millis {
        self.0.now_ms()
    }

    /// The test clock's monotonic time and a millisecond for each earlier reading.
    fn instant(&self) -> Instant {
        self.0.instant() + Duration::from_millis(self.1.fetch_add(1, Ordering::SeqCst))
    }
}

/// The clock's course.
fn line(clock: &DisciplinedClock) -> Line {
    clock.discipline.borrow().line.expect("a sample was taken")
}
