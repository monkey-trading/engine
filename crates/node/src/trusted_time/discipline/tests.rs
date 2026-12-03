use super::*;
use crate::clock::test_clock::TestClock;

/// The drift bound the release configs set.
const MAX_DRIFT: Duration = Duration::from_secs(15);
/// The radius the release configs' servers sign, and a round trip to them.
const RADIUS_MS: Millis = 3_000;
const ROUND_TRIP_MS: Millis = 40;
/// How fast the staging guests' clocks ran, in parts per million.
const GUEST_FAST_PPM: i64 = 2_000;
/// True time between rounds ten seconds apart on a clock running `GUEST_FAST_PPM` fast.
const ROUND_TRUE_MS: u64 = 9_980;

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
fn after_a_gap_longer_than_the_grace_the_next_sample_sets_the_clock_afresh() {
    let (host, clock) = clocks(0);
    clock.sampled(&honest_sample(&host, 0));
    host.advance(NO_SAMPLE_GRACE + Duration::from_secs(1));
    // Far beyond the drift bound, as a clock left running for long might be: it is set, not refused.
    clock.sampled(&honest_sample(&host, 60_000));
    let error = clock.now_ms() - host.true_ms();
    assert!((59_500..=60_500).contains(&error), "{error}");
    assert_eq!(clock.discipline.borrow().points.len(), 1, "the samples before the gap are dropped");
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
    let host = Arc::new(TestClock::running_fast(fast_ppm));
    let clock = DisciplinedClock::new(host.clone(), MAX_DRIFT);
    (host, clock)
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

/// The clock's course.
fn line(clock: &DisciplinedClock) -> Line {
    clock.discipline.borrow().line.expect("a sample was taken")
}
