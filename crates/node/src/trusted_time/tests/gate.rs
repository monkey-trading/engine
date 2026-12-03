//! The gate the sequencer checks each stamp against.

use super::*;

const MAX_DRIFT: Duration = Duration::from_secs(10);
/// True time when the sample is taken.
const TRUE_MS: Millis = 1_792_502_815_000;
const SECOND: Duration = Duration::from_secs(1);

#[test]
fn before_the_first_sample_nothing_passes_and_the_alert_waits_for_the_grace() {
    let (logs, _guard) = Logs::capture();
    let start = Instant::now();
    let mut gate = TimeGate::new(MAX_DRIFT, start);
    assert!(!gate.admit(TRUE_MS, TRUE_MS, start));
    assert!(!gate.admit(TRUE_MS, TRUE_MS, start + NO_SAMPLE_GRACE));
    assert_eq!(logs.critical("trusted_time_unavailable"), 0);
    assert!(!gate.admit(TRUE_MS, TRUE_MS, start + NO_SAMPLE_GRACE + Duration::from_millis(1)));
    assert!(!gate.admit(TRUE_MS, TRUE_MS, start + 2 * NO_SAMPLE_GRACE));
    assert_eq!(logs.critical("trusted_time_unavailable"), 1);
}

#[test]
fn a_stamp_within_the_bound_of_every_time_the_sample_allows_passes() {
    let (logs, _guard) = Logs::capture();
    let now = Instant::now();
    let mut gate = sampled(now);
    // The sample allows TRUE_MS ± 3s, so a stamp must be within 7s of TRUE_MS.
    assert!(gate.admit(TRUE_MS - 7_000, TRUE_MS - 7_000, now));
    assert!(gate.admit(TRUE_MS + 7_000, TRUE_MS + 7_000, now));
    assert!(!gate.admit(TRUE_MS + 7_001, TRUE_MS + 7_001, now));
    assert!(!gate.admit(TRUE_MS - 7_001, TRUE_MS - 7_001, now));
    assert_eq!(logs.critical("clock_drift"), 1);
}

#[test]
fn a_host_clock_beyond_the_bound_halts_even_when_the_stamp_is_held_within_it() {
    let (logs, _guard) = Logs::capture();
    let now = Instant::now();
    let mut gate = sampled(now);
    // The host clock stepped back an hour; the stamp stays at the last one, within the bound.
    assert!(!gate.admit(TRUE_MS - 3_600_000, TRUE_MS, now));
    assert_eq!(logs.critical("clock_drift"), 1);
}

#[test]
fn a_stamp_held_beyond_the_bound_halts_even_when_the_host_clock_is_within_it() {
    let (logs, _guard) = Logs::capture();
    let now = Instant::now();
    let mut gate = sampled(now);
    // The last stamp, recovered from the log, is ahead of true time by more than the bound.
    assert!(!gate.admit(TRUE_MS, TRUE_MS + 20_000, now));
    assert_eq!(logs.critical("clock_drift"), 1);
}

#[test]
fn the_first_sample_starts_sequencing_and_a_stamp_back_within_the_bound_resumes_it() {
    let (logs, _guard) = Logs::capture();
    let start = Instant::now();
    let mut gate = TimeGate::new(MAX_DRIFT, start);
    assert!(!gate.admit(TRUE_MS, TRUE_MS, start));
    gate.update(sample(start));
    assert!(gate.admit(TRUE_MS, TRUE_MS, start));
    assert_eq!((logs.count("sequencing started"), logs.count("sequencing resumed")), (1, 0));
    assert!(!gate.admit(TRUE_MS + 20_000, TRUE_MS + 20_000, start));
    assert!(gate.admit(TRUE_MS, TRUE_MS, start));
    assert_eq!((logs.count("sequencing started"), logs.count("sequencing resumed")), (1, 1));
}

#[test]
fn the_bound_moves_on_with_monotonic_time_since_the_sample() {
    let now = Instant::now();
    let mut gate = sampled(now);
    let later = now + 30 * SECOND;
    assert!(gate.admit(TRUE_MS + 30_000, TRUE_MS + 30_000, later));
    assert!(!gate.admit(TRUE_MS, TRUE_MS, later));
}

#[test]
fn the_upper_bound_moves_on_by_the_elapsed_time_rounded_up() {
    let now = Instant::now();
    let mut gate = sampled(now);
    // 30.0005s on, the latest true time is TRUE_MS + 3s + 30.001s, so the lowest stamp allowed is
    // that less the 10s bound.
    let later = now + 30 * SECOND + Duration::from_micros(500);
    assert!(!gate.admit(TRUE_MS + 23_000, TRUE_MS + 23_000, later));
    assert!(gate.admit(TRUE_MS + 23_001, TRUE_MS + 23_001, later));
}

#[test]
fn a_sample_older_than_the_grace_halts_even_a_stamp_within_its_bound() {
    let (logs, _guard) = Logs::capture();
    let now = Instant::now();
    let mut gate = sampled(now);
    assert!(gate.admit(TRUE_MS + 60_000, TRUE_MS + 60_000, now + NO_SAMPLE_GRACE));
    assert!(!gate.admit(TRUE_MS + 61_000, TRUE_MS + 61_000, now + 61 * SECOND));
    assert_eq!(logs.critical("trusted_time_unavailable"), 1);
    assert_eq!(logs.critical("clock_drift"), 0);
}

#[test]
fn sequencing_resumes_once_a_sample_within_the_bound_arrives() {
    let (logs, _guard) = Logs::capture();
    let start = Instant::now();
    let mut gate = TimeGate::new(MAX_DRIFT, start);
    let later = start + 61 * SECOND;
    assert!(!gate.admit(TRUE_MS, TRUE_MS, later));
    assert!(!gate.admit(TRUE_MS, TRUE_MS, later));
    gate.update(sample(later));
    assert!(gate.admit(TRUE_MS, TRUE_MS, later));
    assert_eq!(logs.count("sequencing resumed"), 1);
    assert_eq!(logs.count("refused=2"), 1);
}

#[test]
fn a_halt_alerts_once_and_again_only_when_its_reason_changes() {
    let (logs, _guard) = Logs::capture();
    let now = Instant::now();
    let mut gate = sampled(now);
    // Drift, repeated: one alert.
    (0..3).for_each(|_| assert!(!gate.admit(TRUE_MS + 20_000, TRUE_MS + 20_000, now)));
    assert_eq!(logs.critical("clock_drift"), 1);
    // Still halted, now for want of a sample: a second alert.
    assert!(!gate.admit(TRUE_MS + 61_000, TRUE_MS + 61_000, now + 61 * SECOND));
    assert_eq!(logs.critical("trusted_time_unavailable"), 1);
    // Resumed, then drifting again: a new halt alerts again.
    gate.update(sample(now + 61 * SECOND));
    assert!(gate.admit(TRUE_MS, TRUE_MS, now + 61 * SECOND));
    assert!(!gate.admit(TRUE_MS + 20_000, TRUE_MS + 20_000, now + 61 * SECOND));
    assert_eq!(logs.critical("clock_drift"), 2);
    assert_eq!(logs.count("sequencing resumed"), 1);
}

#[test]
fn the_signing_clock_reads_the_host_clock_only_while_the_latest_sample_bounds_it() {
    let clock = Arc::new(TestClock::at(TRUE_MS));
    let (samples, latest) = watch::channel(None);
    let signing = TrustedClock::new(clock.clone(), latest, MAX_DRIFT);
    assert_eq!(signing.now_ms(), None, "before the first sample");
    samples.send_replace(Some(sample(clock.instant())));
    // The sample allows TRUE_MS ± 3s, so the host clock must be within 7s of TRUE_MS.
    for (skew, read) in [(0, Some(TRUE_MS)), (7_000, Some(TRUE_MS + 7_000)), (-7_000, Some(TRUE_MS - 7_000))] {
        clock.skew(skew);
        assert_eq!(signing.now_ms(), read, "skewed {skew}ms");
    }
    for skew in [7_001, -7_001, 30_000] {
        clock.skew(skew);
        assert_eq!(signing.now_ms(), None, "skewed {skew}ms");
    }
    clock.skew(0);
    clock.advance(NO_SAMPLE_GRACE);
    assert_eq!(signing.now_ms(), Some(clock.now_ms()), "a sample as old as the grace");
    clock.advance(Duration::from_millis(1));
    assert_eq!(signing.now_ms(), None, "a sample older than the grace");
    let true_ms = clock.true_ms();
    samples.send_replace(Some(Sample {
        at: clock.instant(),
        earliest_ms: true_ms - 3_000,
        latest_ms: true_ms + 3_000,
    }));
    assert_eq!(signing.now_ms(), Some(true_ms), "a fresh sample");
}

#[test]
fn the_estimate_moves_the_last_sample_on_by_the_monotonic_clock_past_the_grace() {
    let clock = Arc::new(TestClock::at(TRUE_MS));
    let (samples, latest) = watch::channel(None);
    let estimate = TrustedClock::new(clock.clone(), latest, MAX_DRIFT);
    assert_eq!(estimate.since_sample_ms(), None, "before the first sample");
    samples.send_replace(Some(Sample {
        at: clock.instant(),
        earliest_ms: TRUE_MS - 3_000,
        latest_ms: TRUE_MS + 3_000,
    }));
    // The host's wall clock plays no part, only the time since the sample.
    clock.skew(3_600_000);
    clock.advance(10 * NO_SAMPLE_GRACE);
    assert_eq!(estimate.now_ms(), None, "the sample is past the grace");
    let elapsed = 10 * NO_SAMPLE_GRACE.as_millis() as Millis;
    assert_eq!(estimate.since_sample_ms(), Some(TRUE_MS + 3_000 + elapsed), "the upper bound, moved on");
}

#[test]
fn the_upper_bound_widens_the_time_since_the_sample_by_the_slowest_clock_rate_and_rounds_up() {
    let clock = Arc::new(TestClock::at(TRUE_MS));
    let (samples, latest) = watch::channel(None);
    let estimate = TrustedClock::new(clock.clone(), latest, MAX_DRIFT);
    assert_eq!(estimate.upper_bound_ms(500), None, "before the first sample");
    samples.send_replace(Some(sample(clock.instant())));
    clock.skew(-3_600_000);
    // An hour on a clock up to 500 ppm slow is up to 3,600,000 / 0.9995 ms of true time: 1,801 ms more.
    clock.advance(Duration::from_secs(3_600));
    assert_eq!(estimate.upper_bound_ms(500), Some(TRUE_MS + 3_000 + 3_600_000 + 1_801));
    assert_eq!(estimate.upper_bound_ms(0), estimate.since_sample_ms(), "no drift widens nothing");
}

#[test]
fn the_drift_bounds_widen_both_ways_from_one_sample() {
    let clock = Arc::new(TestClock::at(TRUE_MS));
    let (samples, latest) = watch::channel(None);
    let estimate = TrustedClock::new(clock.clone(), latest, MAX_DRIFT);
    assert_eq!(estimate.drift_bounds_ms(500), None, "before the first sample");
    samples.send_replace(Some(sample(clock.instant())));
    clock.advance(Duration::from_secs(3_600));
    // An hour at up to 500 ppm either way: 1,801 ms more on the upper bound, as much off the lower.
    let (lower, upper) = (TRUE_MS - 3_000 + 3_600_000 - 1_801, TRUE_MS + 3_000 + 3_600_000 + 1_801);
    assert_eq!(estimate.drift_bounds_ms(500), Some((lower, upper)));
    assert_eq!(Some(upper), estimate.upper_bound_ms(500), "the upper bound is upper_bound_ms's");
    assert_eq!(estimate.drift_bounds_ms(0), estimate.reached_ms().zip(estimate.since_sample_ms()));
}

#[test]
fn stamps_after_a_long_halt_follow_the_clock_not_the_pace_from_before_it() {
    let at = Instant::now();
    let mut gate = sampled(at);
    let ts = gate.stamp(TRUE_MS, 0, at);
    assert!(gate.admit(TRUE_MS, ts, at));
    // An hour with no sample on a monotonic clock running 0.2% fast: 3607.2s of it, 3600s of true time.
    let later = at + Duration::from_millis(3_607_200);
    let true_ms = TRUE_MS + 3_600_000;
    assert!(!gate.admit(true_ms, gate.stamp(true_ms, ts, later), later), "the grace has run out");
    // A fresh sample resumes sequencing at the clock, not 7.2s ahead of it where the old pace has run.
    gate.update(Sample { at: later, earliest_ms: true_ms - 3_000, latest_ms: true_ms + 3_000 });
    let resumed = gate.stamp(true_ms, ts, later);
    assert_eq!(resumed, true_ms);
    assert!(gate.admit(true_ms, resumed, later));
    // From there the pace runs on from the resumed stamp.
    let next = later + SECOND;
    assert_eq!(gate.stamp(true_ms + 1_000, resumed, next), true_ms + 1_000);
}

#[test]
fn stamps_after_a_halt_that_ended_while_something_else_held_sequencing_follow_the_clock() {
    let at = Instant::now();
    let mut gate = sampled(at);
    let ts = gate.stamp(TRUE_MS, 0, at);
    assert!(gate.admit(TRUE_MS, ts, at));
    let later = at + Duration::from_millis(3_607_200);
    let true_ms = TRUE_MS + 3_600_000;
    assert!(!gate.admit(true_ms, gate.stamp(true_ms, ts, later), later), "the grace has run out");
    // The halt ends while the liveness rule holds stamps, which records it through `observe` alone.
    gate.update(Sample { at: later, earliest_ms: true_ms - 3_000, latest_ms: true_ms + 3_000 });
    assert!(gate.observe(true_ms, true_ms, later));
    // The first stamp once the hold lifts is still the clock's, not the pace from before the halt.
    let resumed = gate.stamp(true_ms, ts, later);
    assert_eq!(resumed, true_ms);
    assert!(gate.admit(true_ms, resumed, later));
    assert_eq!(gate.stamp(true_ms + 1_000, resumed, later + SECOND), true_ms + 1_000);
}

// ── Helpers ──

/// A sample taken at `at`, when true time was `TRUE_MS` ± 3s.
fn sample(at: Instant) -> Sample {
    Sample { at, earliest_ms: TRUE_MS - 3_000, latest_ms: TRUE_MS + 3_000 }
}

/// A gate holding `sample(at)`.
fn sampled(at: Instant) -> TimeGate {
    let mut gate = TimeGate::new(MAX_DRIFT, at);
    gate.update(sample(at));
    gate
}

#[test]
fn the_trusted_clocks_state_names_whether_and_why_trusted_time_holds() {
    let clock = Arc::new(TestClock::at(TRUE_MS));
    let (samples, receiver) = watch::channel(None);
    let trusted = TrustedClock::new(clock.clone(), receiver, MAX_DRIFT);
    assert_eq!(trusted.state(), TimeState::Starting);
    let sample = Sample { at: clock.instant(), earliest_ms: TRUE_MS - 1_000, latest_ms: TRUE_MS + 1_000 };
    samples.send_replace(Some(sample));
    let sampled = TimeState::Sampled { last_sample_ms: TRUE_MS - 1_000 };
    assert_eq!(trusted.state(), sampled);
    // The value moves only with a new sample, not with the time since.
    clock.advance(SECOND * 5);
    assert_eq!(trusted.state(), sampled);
    clock.skew(60_000);
    assert_eq!(trusted.state(), TimeState::Held { cause: HeldCause::Drift, last_sample_ms: TRUE_MS - 1_000 });
    clock.skew(0);
    clock.advance(NO_SAMPLE_GRACE + SECOND);
    assert_eq!(trusted.state(), TimeState::Held { cause: HeldCause::NoSample, last_sample_ms: TRUE_MS - 1_000 });
}
