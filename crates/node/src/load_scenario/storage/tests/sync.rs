use super::*;

/// A window's tails, as the runs of 2027-01-01 logged them, with the longest hold of any of the log's syncs in it.
/// `(budget, quantile, figure, bar)` in the breach's unit.
type Tails = [(&'static str, &'static str, f64, f64); 2];

/// The windows of those runs that the probe saw no stall in, or whose stall's holds the tails stood past, with
/// the longest hold of any sync and the node's bytes for each command: the ten-times leg of #2593's run, its
/// window 3, and #2388's, its window 3, and #2592's launch-flow window 4.
fn windows_of_2027_01_01() -> [(&'static str, Tails, u64, f64); 3] {
    [
        (
            "#2593 ten times, window 3",
            [("order_to_fill_us", "p99", 118_881.0, 37_025.0), ("order_to_fill_us", "p999", 221_385.0, 148_100.0)],
            214,
            3_525.0,
        ),
        (
            "#2388 ten times, window 3",
            [("order_to_fill_us", "p99", 612_140.0, 39_250.0), ("order_to_fill_us", "p999", 750_165.0, 157_000.0)],
            742,
            2_909.0,
        ),
        (
            "#2592 ten times, window 4",
            [("order_to_fill_us", "p99", 199_036.0, 34_150.0), ("stream_lag_ms", "p99", 194.0, 137.0)],
            209,
            3_046.0,
        ),
    ]
}

/// The node's own times for its filled market orders in a window whose tails the syncs explain: most at 3 ms, 5% at
/// the tail of the window.
fn node_in(tail_ms: f64) -> Slow {
    let mut times = vec![3.0; 950];
    times.extend([tail_ms; 50]);
    Slow { hold: Duration::from_micros(300), lateness: Duration::ZERO, node: node_times(&times), ..Slow::default() }
}

fn breaches_of(tails: &Tails) -> Vec<Breach> {
    tails.iter().map(|(b, q, figure, bar)| breach(b, q, *figure, *bar)).collect()
}

/// A tail the log's longest sync explains is excused where the node was quiet and its own tail stands within the
/// bar and that hold, with no stall the probe saw, and not where the node wrote more than a passing run, the tail
/// stands past the bar and the hold, or the longest sync was no stall.
#[test]
fn a_tail_within_the_longest_sync_of_the_log_is_excused_when_the_node_wrote_no_more_than_a_passing_run() {
    let pace = |bytes: f64| Pace { io_wait_per_io: Some(Duration::from_micros(170)), bytes_per_command: Some(bytes) };
    for (window, tails, longest_ms, bytes) in windows_of_2027_01_01() {
        let breaches = breaches_of(&tails);
        let mut log = held(0, 300);
        log.longest_any = Duration::from_millis(longest_ms);
        let storage = Storage::default();
        let node = node_in(longest_ms as f64 / 2.0);
        let quiet = pace(bytes).quiet().then_some(&node);
        assert_eq!(decide(&breaches, Some(&storage), &log, None, quiet), vec![Rule::Sync; 2], "{window}");
        let why = excuse(&breaches, &storage, &log, None, quiet).expect(window);
        assert!(why.reason.contains("longest sync") && !why.stalled, "{window}: {why:?}");
        // A node that wrote twice what a passing run did is the cause of a long sync, not the storage.
        assert!(!pace(bytes.max(3_525.0) * 2.0).quiet(), "{window}");
        assert_eq!(excuse(&breaches, &storage, &log, None, None), None, "{window}: not quiet");
        // A slowdown the node itself makes leaves the syncs short, so the tails stand past bar and hold.
        let mut fast = log;
        fast.longest_any = Duration::from_millis(longest_ms / 4 + 50);
        let slower: Vec<Breach> = breaches.iter().map(|b| Breach { figure: b.figure * 5.0, ..*b }).collect();
        assert_eq!(excuse(&slower, &storage, &fast, None, quiet), None, "{window}: tails 5 times over, syncs not");
        // A node whose own tail stands past the bar and the hold is not explained by them, whatever the client saw.
        let late = node_in(longest_ms as f64 * 3.0 + 1_000.0);
        let order_tails: Vec<Breach> = breaches.iter().filter(|b| b.budget == "order_to_fill_us").cloned().collect();
        assert_eq!(excuse(&order_tails, &storage, &log, None, Some(&late)), None, "{window}: the node's own tail");
        // A tail a microsecond past the bar and the hold is not within them.
        let at = &breaches[0];
        let unit = if at.budget.ends_with("_ms") { 1.0 } else { 1e3 };
        let edge = Breach { figure: at.bar + longest_ms as f64 * unit + 1.0, ..*at };
        assert_eq!(decide(&[edge], Some(&storage), &log, None, quiet), [Rule::Unexplained], "{window}");
        // Never a median, and a stall the probe saw still explains what it does.
        let median = Breach { budget: "order_to_fill_us", quantile: "p50", figure: 8_000.0, bar: 7_000.0 };
        assert_eq!(decide(&[median], Some(&storage), &log, None, quiet), [Rule::Unexplained], "{window}");
        let stalled = window_with_stall();
        let both = Held { longest: log.longest_any, ..log };
        assert_eq!(
            decide(&breaches, Some(&stalled), &both, None, quiet),
            vec![Rule::Stall; 2],
            "{window}: the stall first"
        );
    }
}

/// A window the probe saw a 240 ms stall in, for the stall to take a tail first.
fn window_with_stall() -> Storage {
    super::window(super::stall())
}

/// A sync under `STALLED` is no stall of the storage's, even with the tail within the bar and that hold.
#[test]
fn a_sync_under_the_stall_threshold_explains_no_tail() {
    let small = [breach("order_to_fill_us", "p99", 70_000.0, 36_250.0)];
    let storage = Storage::default();
    let node = node_in(10.0);
    let mut log = held(0, 300);
    log.longest_any = Duration::from_millis(49);
    assert_eq!(excuse(&small, &storage, &log, None, Some(&node)), None);
    log.longest_any = Duration::from_millis(50);
    assert!(excuse(&small, &storage, &log, None, Some(&node)).is_some());
}

/// The node's bytes for each command bound `Pace::quiet` with no regard to the disks' wait for each I/O, at ten
/// times launch flow's, which `Pace::slow` still holds to a passing run's at launch flow.
#[test]
fn a_pace_is_quiet_when_the_node_wrote_no_more_than_a_passing_run_whatever_the_disks_waited() {
    let pace = |wait_us: Option<u64>, bytes: Option<f64>| Pace {
        io_wait_per_io: wait_us.map(Duration::from_micros),
        bytes_per_command: bytes,
    };
    assert!(pace(None, Some(3_700.0)).quiet());
    assert!(!pace(None, Some(3_701.0)).quiet());
    assert!(!pace(None, None).quiet());
    assert!(!pace(Some(2_521), Some(3_525.0)).slow(), "a slow pace keeps a passing run's bytes at launch flow");
}
