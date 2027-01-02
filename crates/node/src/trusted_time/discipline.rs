//! The node's wall clock, disciplined by trusted time.
//!
//! A node builds one `DisciplinedClock` for the life of its process (`node::run`). Trusted time therefore
//! disciplines the clock while a member follows, as well as while it holds a turn. The sequencer, the price feeds,
//! the API and a member's standby all read that one clock.
//!
//! The host sets the guest's wall clock, which reads the emulated real-time clock once at boot and can
//! then run at another rate than true time (`docs/enclave.md`, "The guest's clock"). Once a sample has
//! come, `DisciplinedClock` reads none of it: it reads monotonic time, whose rate Secure TSC keeps out
//! of the host's hands, moved onto true time as the samples place it. The servers sign the second rounded
//! down, so each sample places true time in the second past its midpoint, half a second past it on
//! average. The first sample sets the clock there. A later one that puts true time beyond
//! `time.max_drift` of the clock moves nothing, and the gate halts on it as it does on any clock beyond
//! the bound; after more than `NO_SAMPLE_GRACE` without a sample the bound widens by `GAP_DRIFT_PPB` of
//! the time since the clock last took one, as far as its projection can have drifted, and a sample within
//! that sets the clock afresh, keeping the fitted rate while samples within `RATE_WINDOW` remain to fit
//! it. Otherwise a sample within the bound corrects the clock, which runs at monotonic time's rate
//! corrected by a rate fitted across the samples of the last `RATE_WINDOW`. Over `SLEW_TIME` it slews off
//! only how far it lies from the times within half a second of every time the recent samples agree on
//! (`Discipline::agreed`): those that every course of true time through each sample's second, at a rate
//! within `MAX_RATE_PPB` of monotonic time's, puts it at. True time is among them whenever the samples
//! are honest, so the clock is within half a second of it, as a sample's estimate, half a second past its
//! midpoint, is, and within the agreed times once they narrow. A sample's second says nothing finer, and
//! slewing to each estimate would chase its rounding; rounds started across the second
//! (`trusted_time::run`) narrow the agreed times to tens of milliseconds. Both the rate and the slew are
//! bounded, so between sets the clock never runs backwards and never moves more than `MAX_RATE_PPB` plus
//! `MAX_SLEW_PPB` away from monotonic time's rate.
//!
//! Inside the enclave the clock also keeps the guest kernel's wall clock near itself (`keeping_wall`), at
//! each sample and every `WALL_EVERY` between them, so the readers that still read it, as TLS and the
//! archive's signatures do, stay on trusted time however long the guest runs. While the guest's wall clock cannot be
//! set, the clock raises the Warning `wall_clock_unset` once. It resolves the Warning at the next setting that
//! succeeds. Moving the wall clock back, however far, leaves a page the alert outbox wrote before it no more than
//! its lifetime to retry (`alerts::outbox`).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::Context;
use engine_core::types::Millis;
use nix::sys::time::TimeSpec;
use nix::time::{ClockId, clock_settime};
use tokio::sync::watch;
use tracing::{debug, info, warn};

use crate::clock::Clock;
use crate::trusted_time::gate::check_sample;
use crate::trusted_time::{NO_SAMPLE_GRACE, Sample, floor_millis};

const NANOS_PER_MILLI: i128 = 1_000_000;
/// Parts per billion in one.
const PPB: i128 = 1_000_000_000;
/// How far past a sample's midpoint true time is placed. Every server the release configs name signs
/// the second rounded down, so true time lay within the second past the midpoint, half a second past it
/// on average.
const MIDPOINT_LAG_NS: i128 = 500 * NANOS_PER_MILLI;
/// The span of samples the rate is fitted across: long enough to hold several of the hourly samples a
/// rotation-set member takes between its turns.
const RATE_WINDOW: Duration = Duration::from_secs(3 * 3_600);
/// The most samples kept: three hours of a node's rounds ten seconds apart.
const MAX_POINTS: usize = 1_200;
/// How far the guest kernel's wall clock may be from this clock before it is set to it.
const WALL_STEP_MS: Millis = 100;
/// How often the wall clock is brought to this clock between samples: on a guest running 0.2% fast it
/// gains 20ms in that time.
pub const WALL_EVERY: Duration = Duration::from_secs(10);
/// The least span a rate is estimated from. Over a shorter span, a midpoint's whole second weighs more
/// than the rate.
const MIN_RATE_SPAN: Duration = Duration::from_secs(300);
/// The most the estimated rate departs from monotonic time's: 0.5%, past the 0.2% an SEV-SNP guest
/// has been measured to run fast.
const MAX_RATE_PPB: i128 = 5_000_000;
/// How long a correction to the agreed times takes to slew off.
const SLEW_TIME: Duration = Duration::from_secs(60);
/// The span of samples the agreed times are taken across: long enough for rounds at one share of a second
/// on a guest 0.2% off true time's rate to sweep the second three times.
const AGREED_SPAN: Duration = Duration::from_secs(30 * 60);
/// The most samples the agreed times are taken across, so their cost, which grows with the square of
/// their number, keeps a sample's work small: the span's rounds ten seconds apart.
const MAX_AGREED: usize = 180;
/// The fastest slew: 0.25%. With `MAX_RATE_PPB`, the clock stays within 0.75% of monotonic time's
/// rate, inside the 1% by which the pace of sequenced time gives way (`clock::StampPace`).
const MAX_SLEW_PPB: i128 = 2_500_000;
/// How fast the clock's projection can run from true time while no sample comes: monotonic time within
/// `MAX_RATE_PPB` of true time's rate, a fitted rate of up to as much again, and a slew: 1.25%.
const GAP_DRIFT_PPB: i128 = 2 * MAX_RATE_PPB + MAX_SLEW_PPB;

/// The clock's course from monotonic time `at`, where it read `ns` nanoseconds since the epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Line {
    at: Instant,
    ns: i128,
    /// How far the clock's rate departs from monotonic time's, in parts per billion.
    rate_ppb: i128,
    /// A correction added at `slew_ppb` for `slew_for` from `at`.
    slew_ppb: i128,
    slew_for: Duration,
}

/// What a sample did to the clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Taken {
    /// It set the clock: the first sample, or the first after a gap longer than the grace within the
    /// bound the gap widens.
    Set,
    /// It corrected the clock's rate, and its slew towards the times the recent samples agree on, from
    /// where the clock read `clock_ns` at the sample.
    Corrected { agreed: Agreed, clock_ns: i128 },
    /// It put true time beyond the drift bound of the clock, and moved nothing.
    Refused,
    /// It was taken no later than a sample already seen.
    Stale,
}

/// The times, in nanoseconds since the epoch, the recent samples agree true time lies within at a sample,
/// and how many samples agree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Agreed {
    earliest_ns: i128,
    latest_ns: i128,
    samples: usize,
}

/// The samples the clock follows and its course. Pure: the caller passes monotonic time.
#[derive(Clone, Debug)]
struct Discipline {
    max_drift_ms: Millis,
    /// Each accepted sample's monotonic time and true time estimate, in nanoseconds since the epoch,
    /// within `RATE_WINDOW` of the newest.
    points: VecDeque<(Instant, i128)>,
    line: Option<Line>,
    /// The newest sample seen, accepted or not.
    newest: Option<Instant>,
}

/// A wall clock read from monotonic time on the course trusted time's samples set, and from `inner`'s
/// wall clock only before the first sample.
pub struct DisciplinedClock {
    inner: Arc<dyn Clock>,
    /// Written by whichever task takes a sample, and read by every reader of the clock: the watch's lock
    /// lets the sequencer, the feeds and the API read at once, and a member's samples between its turns
    /// feed the same discipline as its node's sampler during them.
    discipline: watch::Sender<Discipline>,
    /// Held by a task taking a sample, so samples are taken one at a time, each on a copy of the latest
    /// discipline that it then replaces: readers wait for the replacement, not for the agreed times and
    /// the fit.
    sampling: Mutex<()>,
    /// Sets the guest kernel's wall clock, with whether the last attempt failed; none outside the enclave.
    wall: Option<(WallSetter, AtomicBool)>,
}

/// Sets a wall clock to the milliseconds since the epoch it is given.
pub type WallSetter = Box<dyn Fn(Millis) -> anyhow::Result<()> + Send + Sync>;

impl Line {
    /// A clock reading `ns` at `at`, at monotonic time's rate.
    fn set(at: Instant, ns: i128) -> Self {
        Self { at, ns, rate_ppb: 0, slew_ppb: 0, slew_for: Duration::ZERO }
    }

    /// The clock at monotonic time `now`, no earlier than `at`. Non-decreasing in `now`: the bounds keep
    /// both rates above zero, so the numerator never falls and is never negative.
    fn ns_at(&self, now: Instant) -> i128 {
        let elapsed = nanos(now.saturating_duration_since(self.at));
        let slewed = elapsed.min(nanos(self.slew_for));
        self.ns + (elapsed * (PPB + self.rate_ppb) + slewed * self.slew_ppb) / PPB
    }

    /// The clock at `now`, in whole milliseconds rounded down.
    fn ms_at(&self, now: Instant) -> Millis {
        Millis::try_from(self.ns_at(now).div_euclid(NANOS_PER_MILLI)).unwrap_or(Millis::MAX)
    }
}

impl Discipline {
    /// A discipline with no sample, refusing samples beyond `max_drift` of its clock.
    fn new(max_drift: Duration) -> Self {
        Self { max_drift_ms: floor_millis(max_drift), points: VecDeque::new(), line: None, newest: None }
    }

    /// Takes `sample` at monotonic time `now`, no earlier than the sample.
    fn sampled(&mut self, sample: &Sample, now: Instant) -> Taken {
        if self.newest.is_some_and(|newest| sample.at <= newest) {
            return Taken::Stale;
        }
        let gap = self.newest.map(|newest| sample.at.saturating_duration_since(newest));
        self.newest = Some(sample.at);
        let estimate = estimate_ns(sample);
        let Some(line) = self.line else {
            self.points = VecDeque::from([(sample.at, estimate)]);
            self.line = Some(Line::set(sample.at, estimate));
            return Taken::Set;
        };
        let at_ms = line.ms_at(sample.at);
        let after_gap = gap.is_some_and(|gap| gap > NO_SAMPLE_GRACE);
        // Across such a gap the clock has run on its projection alone since it last took a sample.
        let drift_ms = match self.points.back() {
            Some((last, _)) if after_gap => {
                let since = nanos(sample.at.saturating_duration_since(*last));
                Millis::try_from(since * GAP_DRIFT_PPB / PPB / NANOS_PER_MILLI).unwrap_or(Millis::MAX)
            }
            _ => 0,
        };
        let bound_ms = self.max_drift_ms.saturating_add(drift_ms);
        if check_sample(sample, bound_ms, at_ms, at_ms, sample.at).is_some() {
            return Taken::Refused;
        }
        self.keep(sample.at, estimate);
        let rate_ppb = self.rate_ppb();
        // Nothing passes the gate across such a gap, so setting the clock afresh moves no stamp that a
        // slew would have.
        if after_gap {
            self.line = Some(Line { rate_ppb, ..Line::set(sample.at, estimate) });
            return Taken::Set;
        }
        let clock_ns = line.ns_at(sample.at);
        let agreed = self.agreed(sample.at);
        // Within half a second of every agreed time: of true time too while the samples are honest, and
        // anywhere in the agreed times once they are no wider than that. Never empty: the agreed times lie
        // within the newest sample's second.
        let from_ns = agreed.earliest_ns.max(agreed.latest_ns - MIDPOINT_LAG_NS);
        let to_ns = agreed.latest_ns.min(agreed.earliest_ns + MIDPOINT_LAG_NS);
        let error = clock_ns.clamp(from_ns, to_ns) - clock_ns;
        let slew_ppb = (error * PPB / nanos(SLEW_TIME)).clamp(-MAX_SLEW_PPB, MAX_SLEW_PPB);
        let slew_for = match slew_ppb {
            0 => Duration::ZERO,
            // Same sign, so positive, and at most the drift bound over the slowest slew.
            _ => Duration::from_nanos(u64::try_from(error * PPB / slew_ppb).unwrap_or(u64::MAX)),
        };
        let now = now.max(sample.at);
        self.line = Some(Line { at: now, ns: line.ns_at(now), rate_ppb, slew_ppb, slew_for });
        Taken::Corrected { agreed, clock_ns }
    }

    /// Starts the correction this discipline's course holds at `now`, if later than it starts, from where
    /// `from`, the clock's course until then, reads at `now`.
    fn start_correction(&mut self, from: Line, now: Instant) {
        if let Some(line) = &mut self.line {
            let at = now.max(line.at);
            (line.at, line.ns) = (at, from.ns_at(at));
        }
    }

    /// Keeps the sample taken at `at` placing true time at `estimate`, dropping those past the window.
    fn keep(&mut self, at: Instant, estimate: i128) {
        self.points.push_back((at, estimate));
        while self.points.len() > MAX_POINTS
            || self.points.front().is_some_and(|(first, _)| at.saturating_duration_since(*first) > RATE_WINDOW)
        {
            self.points.pop_front();
        }
    }

    /// The times true time lies within at monotonic time `at`, the newest sample's, as the kept samples of the
    /// last `AGREED_SPAN`, at most `MAX_AGREED` of them, agree on them. Each puts true time at its own
    /// monotonic time in the second past its midpoint, and true time runs within `MAX_RATE_PPB` of monotonic
    /// time's rate, so the agreed times are those that some course meeting both puts true time at, at `at`.
    /// The samples are taken newest first until one leaves no such course. When every sample is honest, true
    /// time is among the agreed times, whatever the samples' shares of a second, their cadence or the fitted
    /// rate. They lie within the newest sample's second, so are never empty.
    fn agreed(&self, at: Instant) -> Agreed {
        let mut recent = self
            .points
            .iter()
            .rev()
            .take(MAX_AGREED)
            .take_while(|(taken, _)| at.saturating_duration_since(*taken) <= AGREED_SPAN);
        let &(_, newest) = recent.next().expect("the newest sample is kept before its correction");
        // Each older sample's age and second, moved on to `at` at monotonic time's rate and relative to the
        // newest's estimate, as `low` and `high`: a course whose rate departs `r` from monotonic time's meets
        // that second if it puts true time at `at` between `low + r * age` and `high + r * age`.
        let mut seconds: Vec<(i128, i128, i128)> = Vec::new();
        let (mut earliest, mut latest) = (-MIDPOINT_LAG_NS, MIDPOINT_LAG_NS);
        for &(taken, estimate) in recent {
            let age = nanos(at.saturating_duration_since(taken));
            let moved = estimate + age - newest;
            let (low, high) = (moved - MIDPOINT_LAG_NS, moved + MIDPOINT_LAG_NS);
            // Some rate within the bound meets this sample's second.
            let reach = (age * MAX_RATE_PPB).div_euclid(PPB) + 1;
            let (mut from, mut to) = (earliest.max(low - reach), latest.min(high + reach));
            // And one rate meets it and each newer sample's, whose age is smaller: with true time `t` at
            // `at`, (t - high) / age <= (t - low_k) / age_k and (t - high_k) / age_k <= (t - low) / age.
            for &(age_k, low_k, high_k) in &seconds {
                from = at_least(from, high * age_k - low_k * age, age_k - age);
                to = at_most(to, high_k * age - low * age_k, age - age_k);
            }
            if from > to {
                break;
            }
            (earliest, latest) = (from, to);
            seconds.push((age, low, high));
        }
        Agreed { earliest_ns: newest + earliest, latest_ns: newest + latest, samples: seconds.len() + 1 }
    }

    /// The least-squares rate of true time against monotonic time across the samples, as a departure
    /// from monotonic time's in parts per billion, within `MAX_RATE_PPB`; none before they span
    /// `MIN_RATE_SPAN`.
    fn rate_ppb(&self) -> i128 {
        let (Some(&(first_at, first_ns)), Some(&(last_at, _))) = (self.points.front(), self.points.back()) else {
            return 0;
        };
        if last_at.saturating_duration_since(first_at) < MIN_RATE_SPAN {
            return 0;
        }
        // In milliseconds from the first sample: x is monotonic time, y how far true time has moved from
        // it. x is within `RATE_WINDOW`, and each kept sample is within the drift bound, widened by a gap,
        // of a clock that keeps within 0.75% of monotonic time, so with `MAX_POINTS` the sums stay far
        // inside `i128`.
        let n = self.points.len() as i128;
        let (sx, sy, sxx, sxy) = self.points.iter().fold((0, 0, 0, 0), |(sx, sy, sxx, sxy), &(at, ns)| {
            let x = nanos(at.saturating_duration_since(first_at)) / NANOS_PER_MILLI;
            let y = (ns - first_ns) / NANOS_PER_MILLI - x;
            (sx + x, sy + y, sxx + x * x, sxy + x * y)
        });
        // Positive: the samples span at least `MIN_RATE_SPAN`.
        let spread = n * sxx - sx * sx;
        ((n * sxy - sx * sy) * PPB / spread).clamp(-MAX_RATE_PPB, MAX_RATE_PPB)
    }
}

impl DisciplinedClock {
    /// A clock disciplined by samples within `max_drift` of it, reading `inner`'s monotonic time, and
    /// its wall clock until the first sample.
    pub fn new(inner: Arc<dyn Clock>, max_drift: Duration) -> Self {
        Self { inner, discipline: watch::Sender::new(Discipline::new(max_drift)), sampling: Mutex::new(()), wall: None }
    }

    /// This clock, setting `inner`'s wall clock through `set` whenever a sample finds it more than
    /// `WALL_STEP_MS` from this one, as a node does to its guest's inside the enclave.
    pub fn keeping_wall(self, set: WallSetter) -> Self {
        Self { wall: Some((set, AtomicBool::new(false))), ..self }
    }

    /// Brings the wall clock to this clock, as `keep_wall`, once a sample has set it; for the gaps between
    /// samples, every `WALL_EVERY`.
    pub fn keep_wall_now(&self) {
        let line = self.discipline.borrow().line;
        if let Some(line) = line {
            self.keep_wall(line.ms_at(self.inner.instant()));
        }
    }

    /// Sets the wall clock to `ms` if it is more than `WALL_STEP_MS` from it, warning once while that fails.
    fn keep_wall(&self, ms: Millis) {
        let Some((set, failing)) = &self.wall else { return };
        let off_ms = ms.saturating_sub(self.inner.now_ms());
        if off_ms.abs() <= WALL_STEP_MS {
            return;
        }
        match set(ms) {
            Ok(()) => {
                debug!(off_ms, "the guest's wall clock is set to trusted time");
                if failing.swap(false, Ordering::Relaxed) {
                    info!(alert_resolved = "wall_clock_unset", "the guest's wall clock is set to trusted time again");
                }
            }
            // The offset grows while it fails, so it is in the message, not the episode key.
            Err(e) if !failing.swap(true, Ordering::Relaxed) => {
                warn!(
                    alert = "wall_clock_unset",
                    "the guest's wall clock, {off_ms}ms from trusted time, cannot be set: {e:#}"
                )
            }
            Err(e) => debug!(off_ms, "setting the guest's wall clock failed again: {e:#}"),
        }
    }
}

/// Sets the guest kernel's wall clock to `ms`. Monotonic time, which every bound rests on, is untouched.
/// Error cases:
/// - `ms` is before the epoch, or the kernel refuses the setting
pub fn set_guest_wall(ms: Millis) -> anyhow::Result<()> {
    let since_epoch = Duration::from_millis(u64::try_from(ms).context("a time before the epoch")?);
    clock_settime(ClockId::CLOCK_REALTIME, TimeSpec::from(since_epoch)).context("setting CLOCK_REALTIME")
}

impl Clock for DisciplinedClock {
    /// The clock on the course the samples set, or `inner`'s wall clock before the first.
    fn now_ms(&self) -> Millis {
        // Monotonic time is read under the lock, as a correction takes it under the lock, so each
        // reading falls wholly before or after a correction, and none is earlier than the last but
        // across a set.
        let discipline = self.discipline.borrow();
        discipline.line.map_or_else(|| self.inner.now_ms(), |line| line.ms_at(self.inner.instant()))
    }

    /// `inner`'s monotonic time.
    fn instant(&self) -> Instant {
        self.inner.instant()
    }

    /// Takes `sample`, logging when it sets the clock and how far that is from the host's, and keeps the
    /// guest's wall clock with it.
    fn sampled(&self, sample: &Sample) {
        let _sampling = self.sampling.lock().unwrap_or_else(PoisonError::into_inner);
        let mut next = self.discipline.borrow().clone();
        let taken = next.sampled(sample, self.inner.instant());
        self.discipline.send_modify(|discipline| {
            // A correction starts when it replaces the discipline, so no reading after an earlier one
            // precedes it.
            if let (Taken::Corrected { .. }, Some(from)) = (taken, discipline.line) {
                next.start_correction(from, self.inner.instant());
            }
            *discipline = next;
        });
        let line = self.discipline.borrow().line.expect("a sample was taken");
        if matches!(taken, Taken::Set | Taken::Corrected { .. }) {
            self.keep_wall(line.ms_at(self.inner.instant()));
        }
        // How far the host's clock is behind trusted time: a guest clock's start and drift show here.
        let host_behind_ms = line.ms_at(self.inner.instant()).saturating_sub(self.inner.now_ms());
        let (rate_ppm, slew_ppm) = (line.rate_ppb / 1_000, line.slew_ppb / 1_000);
        match taken {
            Taken::Set => info!(host_behind_ms, "the clock is set from trusted time"),
            Taken::Corrected { agreed, clock_ns } => {
                // Where the agreed times lie from the clock, and how many samples narrowed them.
                let offset_ms = |ns: i128| Millis::try_from((ns - clock_ns) / NANOS_PER_MILLI).unwrap_or(Millis::MAX);
                let (agreed_from_ms, agreed_to_ms) = (offset_ms(agreed.earliest_ns), offset_ms(agreed.latest_ns));
                let agreeing = agreed.samples;
                debug!(
                    host_behind_ms,
                    rate_ppm, slew_ppm, agreed_from_ms, agreed_to_ms, agreeing, "the clock follows trusted time"
                )
            }
            // The gate halts on it, with a Critical alert.
            Taken::Refused => debug!(host_behind_ms, "a sample beyond the drift bound of the clock moves it not"),
            Taken::Stale => {}
        }
    }
}

/// Where `sample` places true time when it was taken, in nanoseconds since the epoch: the middle of its
/// bounds, half a second on (`MIDPOINT_LAG_NS`).
fn estimate_ns(sample: &Sample) -> i128 {
    (i128::from(sample.earliest_ms) + i128::from(sample.latest_ms)) * NANOS_PER_MILLI / 2 + MIDPOINT_LAG_NS
}

/// The greater of `bound` and `x / d` rounded down, for `d` below zero, dividing only when that is greater.
fn at_least(bound: i128, x: i128, d: i128) -> i128 {
    if x <= (bound + 1) * d { (-x).div_euclid(-d) } else { bound }
}

/// The lesser of `bound` and `x / d` rounded up, for `d` above zero, dividing only when that is less.
fn at_most(bound: i128, x: i128, d: i128) -> i128 {
    if x <= (bound - 1) * d { -(-x).div_euclid(d) } else { bound }
}

/// `d` in nanoseconds.
fn nanos(d: Duration) -> i128 {
    i128::try_from(d.as_nanos()).unwrap_or(i128::MAX)
}

#[cfg(test)]
mod tests;
