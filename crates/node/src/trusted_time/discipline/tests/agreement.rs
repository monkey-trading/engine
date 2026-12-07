//! The times the samples agree on, and how close to true time the clock settles within them.

use std::ops::Range;

use super::*;
use crate::roughtime::{Reading, VERSION_1};
use crate::trusted_time::{ROUND_LEAD, Reply, agree, share_wait_ms};

/// Rounds ten seconds apart in an hour, and in half an hour.
const HOUR: u64 = 360;
const HALF_HOUR: u64 = HOUR / 2;
/// Servers of the radii the release configs' servers sign, in seconds, each with its round trip in
/// milliseconds, fastest first.
const MIXED_SERVERS: [(u32, Millis); 3] = [(3, 20), (5, 40), (3, 70)];
/// How close to true time the clock settles: well inside the second the samples are good to.
const SETTLED_MS: Millis = 50;
/// How close it settles from rounds at one share of a second, which steps across the second only as fast as
/// the guest's clock is off true time's rate.
const SETTLED_AT_ONE_SHARE_MS: Millis = 75;

/// When the rounds start, each after the last began.
#[derive(Clone, Copy, Debug)]
enum Rounds {
    /// So many milliseconds of the guest's clock apart, at one share of a second, as before rounds started
    /// across the second.
    Fixed(u64),
    /// As the trusted time task starts them, ten seconds apart.
    Shares,
    /// As the task starts them when a silent server holds each round for the 15s drift bound.
    Held,
    /// Ten seconds and a share of a second a generator seeded so picks apart.
    Scrambled(u64),
}

/// A guest clock running `fast_ppm` fast, and the clock disciplined over it.
struct Guest {
    host: Arc<TestClock>,
    clock: DisciplinedClock,
    fast_ppm: i64,
}

#[test]
fn honest_samples_keep_true_time_among_the_agreed_times_whatever_their_shares_cadence_or_rate() {
    // A rate fitted to samples at one share of a second, on a guest off true time's rate, absorbs their
    // rounding; the agreed times do not rest on it.
    let patterns = [Rounds::Fixed(10_000), Rounds::Fixed(15_000), Rounds::Shares, Rounds::Held, Rounds::Scrambled(7)];
    for (rounds, fast_ppm) in patterns.into_iter().flat_map(|rounds| RATES_PPM.map(|ppm| (rounds, ppm))) {
        for start in [20, 79, 500, 999] {
            let guest = Guest::new(start, fast_ppm);
            for round in 0..HOUR {
                guest.start(rounds, round);
                let sample = honest_sample(&guest.host, 0);
                guest.clock.sampled(&sample);
                let agreed = guest.clock.discipline.borrow().agreed(sample.at);
                // Within a millisecond: the test clock counts monotonic time in whole milliseconds.
                let true_ns = i128::from(guest.host.true_ms()) * NANOS_PER_MILLI;
                let (earliest, latest) = (agreed.earliest_ns - NANOS_PER_MILLI, agreed.latest_ns + NANOS_PER_MILLI);
                assert!(
                    (earliest..=latest).contains(&true_ns),
                    "{rounds:?}, {fast_ppm}ppm, {start}ms, round {round}: {agreed:?}, true time {true_ns}"
                );
            }
        }
    }
}

#[test]
fn rounds_the_task_starts_settle_within_50ms_in_half_an_hour_whatever_the_start_and_rate() {
    // Rounds at one share of a second leave a guest on true time's rate wherever its first sample put it.
    for (rounds, fast_ppm) in [Rounds::Shares, Rounds::Held].into_iter().flat_map(|r| RATES_PPM.map(|ppm| (r, ppm))) {
        for start in START_SHARES_MS {
            let guest = Guest::new(start, fast_ppm);
            let errors = guest.errors(rounds, 0..HOUR, |host, _| honest_sample(host, 0));
            guest.assert_held(&errors, &format!("{rounds:?}, {fast_ppm}ppm, {start}ms"));
            let worst = worst(&errors[HALF_HOUR as usize..]);
            assert!(worst <= SETTLED_MS, "{rounds:?}, {fast_ppm}ppm, {start}ms: {worst}ms from true time");
        }
    }
}

#[test]
fn rounds_at_one_share_of_a_second_on_a_guest_off_true_rate_settle_within_75ms_instead_of_cycling() {
    // Staging's rounds before they started across the second, ten seconds of a guest clock 0.2% fast
    // apart, each at a share of a second 20ms below the last's: slewing to each sample's midpoint, the
    // clock chased the rounding between -70ms and +400ms every eight minutes. Off true time's rate, the
    // rounds' share of a second sweeps the second within the agreed span.
    for fast_ppm in RATES_PPM.into_iter().filter(|ppm| *ppm != 0) {
        for start in START_SHARES_MS {
            let guest = Guest::new(start, fast_ppm);
            let errors = guest.errors(Rounds::Fixed(10_000), 0..2 * HOUR, |host, _| honest_sample(host, 0));
            guest.assert_held(&errors, &format!("{fast_ppm}ppm, {start}ms"));
            let worst = worst(&errors[HOUR as usize..]);
            assert!(worst <= SETTLED_AT_ONE_SHARE_MS, "{fast_ppm}ppm, {start}ms: {worst}ms after an hour");
        }
    }
}

#[test]
fn samples_agreed_from_servers_of_mixed_radii_settle_within_50ms_in_an_hour() {
    // Radii of three and five seconds, round trips of 20 to 70ms, and every fifth round one server silent,
    // so the agreed sample's middle moves with the servers that answer and the second each signs.
    for (start, fast_ppm) in START_SHARES_MS.into_iter().flat_map(|start| RATES_PPM.map(|ppm| (start, ppm))) {
        let guest = Guest::new(start, fast_ppm);
        let errors = guest.errors(Rounds::Shares, 0..2 * HOUR, |host, round| {
            mixed_sample(host, (round % 5 == 4).then_some((round / 5 % 3) as usize))
        });
        guest.assert_held(&errors, &format!("{fast_ppm}ppm, {start}ms"));
        let worst = worst(&errors[HOUR as usize..]);
        assert!(worst <= SETTLED_MS, "{fast_ppm}ppm, {start}ms: {worst}ms from true time");
    }
}

#[test]
fn after_a_gap_the_clock_set_afresh_settles_within_50ms_in_ten_minutes_or_half_an_hour_once_its_rate_is_lost() {
    // Twenty minutes with no sample keep the samples the rate is fitted across, and some the agreed times
    // are taken across; an hour keeps only the former; four hours lose both, and five minutes of samples
    // must fit the rate again.
    let gaps = [
        (Duration::from_secs(20 * 60), HOUR / 6),
        (Duration::from_secs(3_600), HOUR / 6),
        (Duration::from_secs(4 * 3_600), HALF_HOUR),
    ];
    for ((gap, settle), fast_ppm) in gaps.into_iter().flat_map(|gap| RATES_PPM.map(|ppm| (gap, ppm))) {
        // True time's departure from the guest's monotonic time's rate, which an hour of samples fits.
        let guest_ppb = -(i128::from(fast_ppm) * PPB) / (1_000_000 + i128::from(fast_ppm));
        for start in START_SHARES_MS {
            let guest = Guest::new(start, fast_ppm);
            let run = format!("{gap:?}, {fast_ppm}ppm, {start}ms");
            let sample = |host: &TestClock, _| honest_sample(host, 0);
            guest.errors(Rounds::Shares, 0..HOUR, sample);
            let fitted = line(&guest.clock).rate_ppb;
            assert!((fitted - guest_ppb).abs() <= 100_000, "{run}: fitted {fitted}ppb before the gap");
            // The next sample sets the clock half a second past its midpoint, keeping the rate across a gap
            // shorter than the window it is fitted across and losing it across a longer one.
            guest.host.advance(gap);
            let set = guest.errors(Rounds::Shares, HOUR..HOUR + 1, sample);
            let line = line(&guest.clock);
            assert_eq!((line.at, line.slew_ppb), (guest.host.instant(), 0), "{run}: slewed");
            if gap < RATE_WINDOW {
                assert!((line.rate_ppb - guest_ppb).abs() <= 100_000, "{run}: rate {}ppb kept", line.rate_ppb);
            } else {
                assert_eq!(line.rate_ppb, 0, "{run}: a rate kept from samples older than its window");
            }
            assert!(set[0] <= 600, "{run}: set {}ms from true time", set[0]);
            let errors = guest.errors(Rounds::Shares, HOUR + 1..HOUR + 1 + settle + HOUR / 6, sample);
            let worst = worst(&errors[settle as usize..]);
            assert!(worst <= SETTLED_MS, "{run}: {worst}ms from true time");
        }
    }
}

#[test]
fn a_sample_whose_second_disagrees_ends_the_agreement_until_it_is_older_than_the_span() {
    // A reply the host held three seconds after the server signed it, between honest ones.
    let guest = Guest::new(START_SHARE_MS, GUEST_FAST_PPM);
    let honest = |host: &TestClock, _| honest_sample(host, 0);
    guest.errors(Rounds::Shares, 0..HOUR, honest);
    assert_eq!(guest.agreed().samples, MAX_AGREED, "a settled clock's samples all agree");
    guest.start(Rounds::Shares, HOUR);
    let held = honest_sample(&guest.host, -3_000);
    guest.clock.sampled(&held);
    let newest = estimate_ns(&held);
    let agreed = guest.agreed();
    assert_eq!(agreed.samples, 1, "an older sample agreed with the held one: {agreed:?}");
    assert!(agreed.earliest_ns >= newest - MIDPOINT_LAG_NS && agreed.latest_ns <= newest + MIDPOINT_LAG_NS);
    // The samples after it agree among themselves and with no sample before it, until it leaves the span.
    let span_rounds = AGREED_SPAN.as_secs() / 10;
    for round in HOUR + 1..HOUR + span_rounds {
        guest.start(Rounds::Shares, round);
        guest.clock.sampled(&honest_sample(&guest.host, 0));
        let agreed = guest.agreed();
        assert_eq!(agreed.samples as u64, round - HOUR, "round {round}: {agreed:?}");
        assert!(guest.error() <= 600, "round {round}: {}ms from true time", guest.error());
    }
    let errors = guest.errors(Rounds::Shares, HOUR + span_rounds..HOUR + span_rounds + HALF_HOUR, honest);
    assert_eq!(guest.agreed().samples, MAX_AGREED, "{:?}", guest.agreed());
    assert!(worst(&errors) <= SETTLED_MS, "{}ms from true time", worst(&errors));
}

#[test]
fn a_settled_clock_moves_not_for_a_sample_beyond_the_drift_bound_and_the_gate_halts_on_it() {
    let (logs, _guard) = Logs::capture();
    let guest = Guest::new(START_SHARE_MS, GUEST_FAST_PPM);
    let errors = guest.errors(Rounds::Shares, 0..HOUR, |host, _| honest_sample(host, 0));
    assert!(worst(&errors[HALF_HOUR as usize..]) <= SETTLED_MS);
    let (host, clock) = (&guest.host, &guest.clock);
    host.advance(Duration::from_secs(10));
    let before = (line(clock), clock.discipline.borrow().points.len());
    let sample = honest_sample(host, 20_000);
    clock.sampled(&sample);
    assert_eq!((line(clock), clock.discipline.borrow().points.len()), before, "a refused sample moved it");
    let mut gate = crate::trusted_time::TimeGate::new(MAX_DRIFT, host.instant());
    gate.update(sample);
    let ms = clock.now_ms();
    assert!(!gate.admit(ms, ms, host.instant()));
    assert_eq!(logs.critical("clock_drift"), 1);
}

// ── Helpers ──

impl Guest {
    /// A guest clock running `fast_ppm` fast, with true time starting `share_ms` into a second.
    fn new(share_ms: Millis, fast_ppm: i64) -> Self {
        let (host, clock) = clocks_from(share_ms, fast_ppm);
        Self { host, clock, fast_ppm }
    }

    /// Moves on `ms` of the guest's clock.
    fn run_for(&self, ms: u64) {
        self.host.advance(Duration::from_millis(guest_to_true(ms, self.fast_ppm)));
    }

    /// Moves on to where round `round` starts, the first at once.
    fn start(&self, rounds: Rounds, round: u64) {
        if round == 0 {
            return;
        }
        let lead = ROUND_LEAD.as_millis() as u64;
        let share = |clock: &DisciplinedClock| share_wait_ms(round, clock.now_ms());
        match rounds {
            Rounds::Fixed(ms) => self.run_for(ms),
            Rounds::Shares => {
                self.run_for(10_000 - lead);
                self.run_for(share(&self.clock));
            }
            Rounds::Held => {
                self.run_for(15_000);
                self.run_for(share(&self.clock));
            }
            Rounds::Scrambled(seed) => {
                let mixed = seed.wrapping_add(round).wrapping_mul(6_364_136_223_846_793_005);
                self.run_for(10_000 + (mixed >> 33) % 1_000);
            }
        }
    }

    /// Takes the sample `next` takes for each of `rounds` started as `start` starts them, and returns for
    /// each the larger of the clock's distances from true time just before and just after taking it: its
    /// course runs straight between samples.
    fn errors(&self, start: Rounds, rounds: Range<u64>, next: impl Fn(&TestClock, u64) -> Sample) -> Vec<Millis> {
        rounds
            .map(|round| {
                self.start(start, round);
                let sample = next(&self.host, round);
                let before = self.error();
                self.clock.sampled(&sample);
                before.max(self.error())
            })
            .collect()
    }

    /// The clock's distance from true time.
    fn error(&self) -> Millis {
        (self.clock.now_ms() - self.host.true_ms()).abs()
    }

    /// The times the samples agree on at the newest.
    fn agreed(&self) -> Agreed {
        let discipline = self.clock.discipline.borrow();
        let newest = discipline.points.back().expect("a sample was kept").0;
        discipline.agreed(newest)
    }

    /// Asserts `errors`, from the first sample on, within half a second of true time and the samples'
    /// rounding of it, or, for a guest more than 0.2% off true time's rate, past the fifteen minutes its rate
    /// takes to fit, as it drifts at twice the fastest slew until five minutes of samples fit it.
    fn assert_held(&self, errors: &[Millis], run: &str) {
        let fitted = if self.fast_ppm.abs() <= GUEST_FAST_PPM { 0 } else { 90 };
        let held = worst(&errors[fitted.min(errors.len())..]);
        assert!(held <= 600, "{run}: {held}ms from true time");
        assert!(worst(errors) <= 1_400, "{run}: {}ms from true time", worst(errors));
    }
}

/// The largest of `errors`.
fn worst(errors: &[Millis]) -> Millis {
    errors.iter().copied().max().unwrap_or(0)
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
