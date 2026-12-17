//! The log's syncs, timed on the node's log-sync thread around each `SyncJob::sync`, and how long they
//! held each window's orders and stream frames, which leave only once the sync that covers their command
//! is done. The sync thread takes every batch queued while one sync runs into the next, so a command
//! staged while a sync runs waits for the rest of it and then the next; one staged while the thread is
//! idle starts the next at once and waits for it alone. Between the start of one sync and the start of
//! the next, a command staged waits from the sum of the two syncs down to the second alone, then the
//! second alone until it starts; one staged while the thread writes the batches before the second waits
//! for a third, which this leaves out. Over the syncs a window counts, that gives the longest hold, the
//! sum of two syncs in a row, and the median hold over the window's time: what a command staged at a
//! moment picked at random waited at least half the time, as the orders, which come at random moments,
//! did.
//!
//! A sync counts in a window as the probe's blocks do (`storage::MARGIN`): one that ended `MARGIN` or
//! more before the generator began taking the window's samples released orders the window took, one
//! that ended after the samples were taken released the next window's, and one that ended in between
//! counts in neither. The generator's times reach the node as how long before the window's line it began
//! and finished taking the samples (`plan::Taken`), read against the line's arrival.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::load_scenario::storage::MARGIN;
use crate::log::SyncJob;

/// The log's syncs, recorded by the sync thread as it runs them (`sync`) and read a window at a time
/// (`take`).
pub(super) struct LogSyncs {
    timed: Mutex<Timed>,
}

/// One call of `SyncJob::sync`: when it began and when it ended.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SyncCall {
    began: Instant,
    ended: Instant,
}

/// The last window's cut, and the syncs that ended after it, in the order they ran, after the one
/// before them.
struct Timed {
    cut: Instant,
    syncs: Vec<SyncCall>,
}

/// What a command staged from the start of the sync before one the window counts to that one's start
/// waits for: the rest of the sync before while it runs (`before` long), then that one alone (`own`),
/// through the idle or the writes between them (`gap`).
#[derive(Clone, Copy, Debug)]
struct Span {
    before: Duration,
    gap: Duration,
    own: Duration,
}

/// What the log's syncs did over a window: the longest any command waited on them, the median hold
/// over the window's time, and how many syncs it counts.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Held {
    pub longest: Duration,
    pub median: Duration,
    pub syncs: usize,
}

impl LogSyncs {
    /// No syncs yet, the first window starting at `since`.
    pub(super) fn new(since: Instant) -> Self {
        LogSyncs { timed: Mutex::new(Timed { cut: since, syncs: Vec::new() }) }
    }

    /// Syncs `job` as the sync thread does, and records how long it took.
    /// Error cases:
    /// - the sync fails
    pub(super) fn sync(&self, job: &SyncJob) -> anyhow::Result<()> {
        let began = Instant::now();
        let synced = job.sync();
        self.record(began, Instant::now());
        synced
    }

    /// Records a sync that `began` and `ended`. The sync thread runs one at a time, so each ends after the
    /// last one recorded.
    fn record(&self, began: Instant, ended: Instant) {
        self.timed.lock().expect("the log's syncs").syncs.push(SyncCall { began, ended });
    }

    /// The window whose samples the generator began taking at `begun` and had taken by `cut`, over the
    /// syncs that ended after the last cut and `MARGIN` or more before `begun`.
    pub(super) fn take(&self, begun: Instant, cut: Instant) -> Held {
        let mut timed = self.timed.lock().expect("the log's syncs");
        let last_cut = timed.cut;
        let counted =
            |sync: &SyncCall| sync.ended > last_cut && sync.ended.checked_add(MARGIN).is_some_and(|at| at <= begun);
        let length = |sync: &SyncCall| sync.ended.saturating_duration_since(sync.began);
        let spans: Vec<Span> = (0..timed.syncs.len())
            .filter(|at| counted(&timed.syncs[*at]))
            .map(|at| {
                let sync = &timed.syncs[at];
                // The first sync of all has none before it, and no time it holds a command from.
                at.checked_sub(1).map(|before| &timed.syncs[before]).map_or(
                    Span { before: Duration::ZERO, gap: Duration::ZERO, own: length(sync) },
                    |before| Span {
                        before: length(before),
                        gap: sync.began.saturating_duration_since(before.ended),
                        own: length(sync),
                    },
                )
            })
            .collect();
        let kept = timed.syncs.iter().position(|sync| sync.ended > cut).unwrap_or(timed.syncs.len());
        timed.syncs.drain(..kept.saturating_sub(1));
        timed.cut = cut;
        let longest = spans.iter().map(|span| span.before + span.own).max().unwrap_or_default();
        Held { longest, median: median_hold(&spans, longest), syncs: spans.len() }
    }
}

/// The longest hold that a command staged at a moment of `spans`' time waited at least half the time, of
/// holds up to `longest`: the time of each span in which a command staged waits at least `x` falls as `x`
/// grows, so it is the last `x`, in nanoseconds, at which that time is half of all of it.
fn median_hold(spans: &[Span], longest: Duration) -> Duration {
    let total: u128 = spans.iter().map(|span| (span.before + span.gap).as_nanos()).sum();
    let past = |x: Duration| -> u128 {
        let waiting = |span: &Span| {
            let running = (span.before + span.own).saturating_sub(x).min(span.before);
            running + if span.own >= x { span.gap } else { Duration::ZERO }
        };
        spans.iter().map(|span| waiting(span).as_nanos()).sum()
    };
    if total == 0 {
        return Duration::ZERO;
    }
    let nanos = |ns: u64| Duration::from_nanos(ns);
    // `past(low)` is at least half the time and `past(high)` under it.
    let (mut low, mut high) = (0u64, u64::try_from(longest.as_nanos()).unwrap_or(u64::MAX).saturating_add(1));
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        if past(nanos(mid)) * 2 >= total {
            low = mid;
        } else {
            high = mid;
        }
    }
    nanos(low)
}

/// The log's part of a window's `LOAD` line: the longest hold, the median hold and how many syncs the
/// window counts.
pub(super) fn describe(held: &Held) -> String {
    format!(
        "[held_ms={} median_hold_ms={:.1} syncs={}]",
        held.longest.as_millis(),
        held.median.as_secs_f64() * 1e3,
        held.syncs
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A recorder whose first window starts at `epoch`, and the instant `ms` after it.
    fn timed() -> (LogSyncs, impl Fn(u64) -> Instant) {
        let epoch = Instant::now();
        (LogSyncs::new(epoch), move |ms| epoch + Duration::from_millis(ms))
    }

    /// A command staged as a 300 ms sync began waits for it and the 250 ms sync after it. One staged while
    /// the thread idles after a sync starts the next at once, so a sync after an idle holds only itself.
    #[test]
    fn the_longest_hold_is_two_syncs_in_a_row() {
        let (syncs, at) = timed();
        syncs.record(at(1_000), at(1_001));
        syncs.record(at(1_001), at(1_301));
        syncs.record(at(1_301), at(1_551));
        assert_eq!(syncs.take(at(24_000), at(24_300)).longest, Duration::from_millis(550), "300 ms and 250 ms");
        let (idle, at) = timed();
        idle.record(at(1_000), at(1_300));
        idle.record(at(2_300), at(2_301));
        let held = idle.take(at(24_000), at(24_300));
        assert_eq!(held.longest, Duration::from_millis(301), "not the second of idle between them");
        // The first sync of all holds its own length.
        let (lone, at) = timed();
        lone.record(at(1_000), at(1_400));
        assert_eq!(lone.take(at(24_000), at(24_300)).longest, Duration::from_millis(400));
    }

    /// A healthy log's 1 ms syncs every 10 ms hold a command 1 ms at the median; one whose syncs ran
    /// back to back through 300 ms of the 400 ms the window spans held one 101 ms at the median: three
    /// quarters of the time it waited for the rest of the 300 ms sync and the 1 ms after it.
    #[test]
    fn the_median_hold_is_what_a_command_staged_at_a_random_moment_waited_half_the_time() {
        let (healthy, at) = timed();
        (0..100).for_each(|n| healthy.record(at(1_000 + 10 * n), at(1_001 + 10 * n)));
        let held = healthy.take(at(24_000), at(24_300));
        assert_eq!((held.median, held.syncs), (Duration::from_millis(1), 100));
        let (stalled, at) = timed();
        stalled.record(at(1_000), at(1_300));
        stalled.record(at(1_300), at(1_301));
        stalled.record(at(1_400), at(1_401));
        let held = stalled.take(at(24_000), at(24_300));
        assert_eq!(held, Held { longest: Duration::from_millis(301), median: Duration::from_millis(101), syncs: 3 });
        assert_eq!(describe(&held), "[held_ms=301 median_hold_ms=101.0 syncs=3]");
        assert_eq!(describe(&Held::default()), "[held_ms=0 median_hold_ms=0.0 syncs=0]");
    }

    /// A sync that ended within `MARGIN` of the samples or while they were taken counts in neither window,
    /// as its orders may be in either; one that ended after the cut counts in the next window, after the
    /// sync before it. A leg's start drops the syncs before it.
    #[test]
    fn a_sync_counts_in_the_window_its_orders_were_taken_in() {
        let (syncs, at) = timed();
        syncs.record(at(10_000), at(10_200));
        syncs.record(at(23_900), at(23_950));
        syncs.record(at(23_950), at(23_952));
        syncs.record(at(23_952), at(24_352));
        // The samples are begun at 24 s and taken 300 ms later.
        let first = syncs.take(at(24_000), at(24_300));
        assert_eq!((first.longest, first.syncs), (Duration::from_millis(200), 1), "the syncs ending by 23,900 ms");
        let second = syncs.take(at(48_000), at(48_300));
        assert_eq!((second.longest, second.syncs), (Duration::from_millis(402), 1), "the 2 ms sync and the 400 ms one");
        assert_eq!(syncs.take(at(72_000), at(72_300)), Held::default(), "no sync since the last window");
        syncs.record(at(72_400), at(72_500));
        syncs.take(at(73_000), at(73_000));
        assert_eq!(syncs.take(at(97_000), at(97_300)), Held::default(), "a leg starting at 73 s");
    }
}
