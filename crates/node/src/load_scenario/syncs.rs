//! The log's syncs, timed on the node's log-sync thread around each `SyncJob::sync`, and how long those
//! that ran through a stall of the storage held each window's orders and stream frames, which leave only
//! once the sync that covers their command is done. The sync thread takes every batch queued while one
//! sync runs into the next, so a command staged while a sync runs waits for the rest of it and then the
//! next; one staged while the thread is idle starts the next at once and waits for it alone. Between the
//! start of one sync and the start of the next, a command staged waits from the sum of the two syncs down
//! to the second alone, then the second alone until it starts; one staged while the thread writes the
//! batches before the second waits for a third, which this leaves out.
//!
//! Only a hold whose two syncs ran through a stall the probe saw, from the first's start to the second's
//! end, is the storage's: one the node's own work drew out on a healthy disk, beside a stall elsewhere in
//! the window, is not. Over those, a window gives the longest hold, the sum of two syncs in a row, and the
//! median hold over the window's time: what a command staged at a moment picked at random waited at least
//! half the time, as the orders, which come at random moments, did, the time no such hold covers counting
//! as none. The longest and median hold over every sync, the storage's or not, are reported beside them; the
//! median of those bounds what a window's slow pace excuses of its order median (`storage::Slow`).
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
/// through the idle or the writes between them (`gap`); and whether the two ran through a stall.
#[derive(Clone, Copy, Debug)]
struct Span {
    before: Duration,
    gap: Duration,
    own: Duration,
    stalled: bool,
}

/// What the log's syncs did over a window: the longest hold and the median hold over the window's time of
/// those that ran through the probe's stalls, the longest and median hold of any, the median bounding a slow pace's
/// excuse (`storage::Slow`), and how many syncs the window counts.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Held {
    pub longest: Duration,
    pub median: Duration,
    pub longest_any: Duration,
    pub median_any: Duration,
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

    /// Starts a leg at `at`: the syncs before it hold none of its orders.
    pub(super) fn start(&self, at: Instant) {
        self.cut(|_| false, at);
    }

    /// The window whose samples the generator began taking at `begun` and had taken by `cut`, over the
    /// syncs that ended after the last cut and `MARGIN` or more before `begun`, a hold counting only when its
    /// syncs ran through one of `stalls`, the times the probe saw the storage stall on its own.
    pub(super) fn take(&self, begun: Instant, cut: Instant, stalls: &[(Instant, Instant)]) -> Held {
        let counted = self.cut(|ended| ended.checked_add(MARGIN).is_some_and(|at| at <= begun), cut);
        let length = |sync: &SyncCall| sync.ended.saturating_duration_since(sync.began);
        let through = |from: Instant, to: Instant| stalls.iter().any(|(began, ended)| *began <= to && *ended >= from);
        let spans: Vec<Span> = counted
            .iter()
            .map(|(before, sync)| {
                // The first sync of all has none before it, and no time it holds a command from.
                let (before, gap, from) = before.map_or((Duration::ZERO, Duration::ZERO, sync.began), |before| {
                    (length(&before), sync.began.saturating_duration_since(before.ended), before.began)
                });
                Span { before, gap, own: length(sync), stalled: through(from, sync.ended) }
            })
            .collect();
        let hold = |span: &Span| span.before + span.own;
        let longest = spans.iter().filter(|span| span.stalled).map(hold).max().unwrap_or_default();
        let longest_any = spans.iter().map(hold).max().unwrap_or_default();
        let every: Vec<Span> = spans.iter().map(|span| Span { stalled: true, ..*span }).collect();
        let (median, median_any) = (median_hold(&spans, longest), median_hold(&every, longest_any));
        Held { longest, median, longest_any, median_any, syncs: spans.len() }
    }

    /// Moves the cut to `cut`, keeping the syncs that ended after it with the one before them, and returns
    /// each sync that ended after the last cut and `counts`, with the one before it.
    fn cut(&self, counts: impl Fn(Instant) -> bool, cut: Instant) -> Vec<(Option<SyncCall>, SyncCall)> {
        let mut timed = self.timed.lock().expect("the log's syncs");
        let last_cut = timed.cut;
        let counted = (0..timed.syncs.len())
            .filter(|at| timed.syncs[*at].ended > last_cut && counts(timed.syncs[*at].ended))
            .map(|at| (at.checked_sub(1).map(|before| timed.syncs[before]), timed.syncs[at]))
            .collect();
        let kept = timed.syncs.iter().position(|sync| sync.ended > cut).unwrap_or(timed.syncs.len());
        timed.syncs.drain(..kept.saturating_sub(1));
        timed.cut = cut;
        counted
    }
}

/// The longest hold that a command staged at a moment of `spans`' time waited at least half the time on
/// syncs that ran through a stall, of holds up to `longest`: the time of each such span in which a command
/// staged waits at least `x` falls as `x` grows, so it is the last `x`, in nanoseconds, at which that time
/// is half of all the spans' time.
fn median_hold(spans: &[Span], longest: Duration) -> Duration {
    let total: u128 = spans.iter().map(|span| (span.before + span.gap).as_nanos()).sum();
    let past = |x: Duration| -> u128 {
        let waiting = |span: &Span| {
            let running = (span.before + span.own).saturating_sub(x).min(span.before);
            running + if span.own >= x { span.gap } else { Duration::ZERO }
        };
        spans.iter().filter(|span| span.stalled).map(|span| waiting(span).as_nanos()).sum()
    };
    if total == 0 || past(Duration::ZERO) * 2 < total {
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

/// The log's part of a window's `LOAD` line: the longest and median holds through the probe's stalls, the
/// longest and median hold of any, and how many syncs the window counts.
pub(super) fn describe(held: &Held) -> String {
    format!(
        "[stalled_hold_ms={} median_stalled_hold_ms={:.1} any_hold_ms={} median_any_hold_ms={:.1} syncs={}]",
        held.longest.as_millis(),
        held.median.as_secs_f64() * 1e3,
        held.longest_any.as_millis(),
        held.median_any.as_secs_f64() * 1e3,
        held.syncs
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A recorder whose first window starts at `epoch`, the instant `ms` after it, and a stall the probe
    /// saw through the whole of the first minute.
    fn timed() -> (LogSyncs, impl Fn(u64) -> Instant, [(Instant, Instant); 1]) {
        let epoch = Instant::now();
        let at = move |ms| epoch + Duration::from_millis(ms);
        (LogSyncs::new(epoch), at, [(epoch, at(60_000))])
    }

    /// A command staged as a 300 ms sync began waits for it and the 250 ms sync after it. The hold of a sync
    /// is its own and the one before it, whatever ran between them: the idle between them is not counted.
    #[test]
    fn the_longest_hold_is_two_syncs_in_a_row() {
        let (syncs, at, stalled) = timed();
        syncs.record(at(1_000), at(1_001));
        syncs.record(at(1_001), at(1_301));
        syncs.record(at(1_301), at(1_551));
        let held = syncs.take(at(24_000), at(24_300), &stalled);
        assert_eq!(held.longest, Duration::from_millis(550), "300 ms and 250 ms");
        let (idle, at, stalled) = timed();
        idle.record(at(1_000), at(1_300));
        idle.record(at(2_300), at(2_301));
        let held = idle.take(at(24_000), at(24_300), &stalled);
        assert_eq!(held.longest, Duration::from_millis(301), "not the second of idle between them");
        // The first sync of all holds its own length.
        let (lone, at, stalled) = timed();
        lone.record(at(1_000), at(1_400));
        assert_eq!(lone.take(at(24_000), at(24_300), &stalled).longest, Duration::from_millis(400));
    }

    /// A healthy log's 1 ms syncs every 10 ms hold a command 1 ms at the median; one whose syncs ran
    /// back to back through 300 ms of the 400 ms the window spans held one 101 ms at the median: three
    /// quarters of the time it waited for the rest of the 300 ms sync and the 1 ms after it.
    #[test]
    fn the_median_hold_is_what_a_command_staged_at_a_random_moment_waited_half_the_time() {
        let (healthy, at, stalled) = timed();
        (0..100).for_each(|n| healthy.record(at(1_000 + 10 * n), at(1_001 + 10 * n)));
        let held = healthy.take(at(24_000), at(24_300), &stalled);
        assert_eq!((held.median, held.syncs), (Duration::from_millis(1), 100));
        let (slow, at, stalled) = timed();
        slow.record(at(1_000), at(1_300));
        slow.record(at(1_300), at(1_301));
        slow.record(at(1_400), at(1_401));
        let held = slow.take(at(24_000), at(24_300), &stalled);
        let hold = Duration::from_millis(301);
        let median = Duration::from_millis(101);
        assert_eq!(held, Held { longest: hold, median, longest_any: hold, median_any: median, syncs: 3 });
        let line =
            "[stalled_hold_ms=301 median_stalled_hold_ms=101.0 any_hold_ms=301 median_any_hold_ms=101.0 syncs=3]";
        assert_eq!(describe(&held), line);
    }

    /// A sync the node's own work drew out to 150 ms on a healthy disk, beside a stall the probe saw
    /// elsewhere in the window, holds nothing the storage answers for: only the 61 ms hold through the
    /// stall counts, and less than half the window's time is held through one, so its median is nothing.
    /// Over every sync, the idle between them holds a command for the next, 1 ms sync, so the median hold of any is
    /// 1 ms. The same back-to-back syncs that hold three quarters of a window at 101 ms hold nothing at the
    /// median when the probe saw a stall through only their last 100 ms.
    #[test]
    fn a_hold_counts_only_when_its_syncs_ran_through_a_stall_the_probe_saw() {
        let (syncs, at, _) = timed();
        for (began, ended) in [(999, 1_000), (1_000, 1_150), (1_150, 1_151), (9_999, 10_000), (10_000, 10_060)] {
            syncs.record(at(began), at(ended));
        }
        syncs.record(at(10_060), at(10_061));
        let held = syncs.take(at(24_000), at(24_300), &[(at(10_010), at(10_050))]);
        let (stalled, longest_any) = (Duration::from_millis(61), Duration::from_millis(151));
        let median_any = Duration::from_millis(1);
        assert_eq!(held, Held { longest: stalled, median: Duration::ZERO, longest_any, median_any, syncs: 6 });
        let (slow, at, _) = timed();
        slow.record(at(1_000), at(1_300));
        slow.record(at(1_300), at(1_301));
        slow.record(at(1_400), at(1_401));
        let held = slow.take(at(24_000), at(24_300), &[(at(1_350), at(1_450))]);
        assert_eq!((held.longest, held.median), (Duration::from_millis(2), Duration::ZERO));
        assert_eq!(slow.take(at(48_000), at(48_300), &[]), Held::default(), "no sync since the last window");
    }

    /// A sync that ended within `MARGIN` of the samples or while they were taken counts in neither window,
    /// as its orders may be in either; one that ended after the cut counts in the next window, after the
    /// sync before it. A leg's start drops the syncs before it.
    #[test]
    fn a_sync_counts_in_the_window_its_orders_were_taken_in() {
        let (syncs, at, stalled) = timed();
        syncs.record(at(10_000), at(10_200));
        syncs.record(at(23_900), at(23_950));
        syncs.record(at(23_950), at(23_952));
        syncs.record(at(23_952), at(24_352));
        // The samples are begun at 24 s and taken 300 ms later.
        let first = syncs.take(at(24_000), at(24_300), &stalled);
        assert_eq!((first.longest, first.syncs), (Duration::from_millis(200), 1), "the syncs ending by 23,900 ms");
        let second = syncs.take(at(48_000), at(48_300), &stalled);
        assert_eq!((second.longest, second.syncs), (Duration::from_millis(402), 1), "the 2 ms sync and the 400 ms one");
        assert_eq!(syncs.take(at(72_000), at(72_300), &stalled), Held::default(), "no sync since the last window");
        syncs.record(at(72_400), at(72_500));
        syncs.start(at(73_000));
        assert_eq!(syncs.take(at(97_000), at(97_300), &stalled), Held::default(), "a leg starting at 73 s");
    }
}
