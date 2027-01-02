use super::*;
use crate::load_scenario::host::{DiskIo, Disks};
use crate::load_scenario::report::{Histogram, Snapshot};
use crate::load_scenario::syncs::Held;
use crate::metrics::Metrics;
use crate::metrics::latency::MARKET_ORDER_BUCKETS;

/// A window of 24 s whose disks completed 300 I/Os and 3 MB a second, as a runner's do at launch flow, and
/// whose probe's longest block, `block`, ended a second before the cut.
fn window(block: Block) -> Storage {
    let io = DiskIo { ops: 7_200, bytes: 72_000_000, flushes: 0 };
    let window = Waited { io_ms: Some(400.0), cpu_ms: Some(1_000.0), disk_io: Some(io) };
    let stalls = vec![Stall { block, ended_us_before_cut: 1_000_000 }];
    Storage { block, stalls, window, secs: 24.0, ..Storage::default() }
}

/// A write blocked `blocked_ms`, over which the disks under the probe's file completed `ops` I/Os
/// moving `bytes`, and no flush.
fn block(blocked_ms: u64, ops: u64, bytes: u64) -> Block {
    let disk_io = Some(DiskIo { ops, bytes, flushes: 0 });
    let host = Waited { io_ms: Some(60.0), cpu_ms: Some(0.0), disk_io };
    Block { blocked: Duration::from_millis(blocked_ms), host }
}

/// A write held 240 ms while the disks under it completed its page and two others. The host's storage
/// wait over it, 60 ms, is averaged over the busy CPUs, as on a loaded runner.
fn stall() -> Block {
    block(240, 3, 12_288)
}

fn breach(budget: &'static str, quantile: &'static str, figure: f64, bar: f64) -> Breach {
    Breach { budget, quantile, figure, bar }
}

/// The log's syncs through the probe's stalls over a window: their longest hold, and their median hold over
/// the window's time.
fn held(longest_ms: u64, median_us: u64) -> Held {
    let (longest, median) = (Duration::from_millis(longest_ms), Duration::from_micros(median_us));
    Held { longest, median, longest_any: longest, median_any: median, syncs: 2_000 }
}

/// The log's syncs over a window the probe's 240 ms stall broke: as long a hold through it, and a healthy
/// log's 1 ms at the median.
fn log_stall() -> Held {
    held(240, 1_000)
}

/// A launch-flow window a 250 ms stall broke, as on the runners whose storage held the log's syncs.
fn stalled_window() -> Vec<Breach> {
    vec![
        breach("order_to_fill_us", "p99", 249_531.0, 35_975.0),
        breach("order_to_fill_us", "p999", 249_531.0, 143_900.0),
        breach("stream_lag_ms", "p99", 198.0, 144.0),
    ]
}

#[test]
fn a_window_the_storage_stalled_on_its_own_is_excused_whatever_the_averaged_storage_wait() {
    let why = excuse(&stalled_window(), &window(stall()), &log_stall(), None, None);
    assert!(why.is_some_and(|why| why.reason.contains("blocked 240 ms") && why.reason.contains("completing 3 I/Os")));
    let unreported = Block { host: Waited { io_ms: None, ..stall().host }, ..stall() };
    assert!(
        excuse(&stalled_window(), &window(unreported), &log_stall(), None, None).is_some(),
        "the pressure files play no part"
    );
}

/// Over a 240 ms block, half the window's rate is 36 I/Os and 360,000 bytes.
#[test]
fn a_window_is_judged_unless_the_host_shows_the_storage_stalled_on_its_own_over_the_block() {
    let flushed = |flushes| Block {
        host: Waited { disk_io: Some(DiskIo { flushes, ..stall().host.disk_io.expect("I/O") }), ..stall().host },
        ..stall()
    };
    let cases = [
        ("a flush, which may destage the node's earlier writes, as a write carrying a preflush does", flushed(1)),
        ("the disks completing half their window's I/O", block(240, 36, 12_288)),
        ("the disks moving half their window's bytes", block(240, 3, 360_000)),
        ("no disk I/O reported", Block { host: Waited { disk_io: None, ..stall().host }, ..stall() }),
    ];
    for (case, held) in cases {
        assert_eq!(excuse(&stalled_window(), &window(held), &log_stall(), None, None), None, "{case}");
    }
    let just_inside = block(240, 35, 359_999);
    assert!(excuse(&stalled_window(), &window(just_inside), &log_stall(), None, None).is_some(), "just under half");
    let quiet = [
        Storage { window: Waited { disk_io: None, ..window(stall()).window }, ..window(stall()) },
        Storage { window: Waited { disk_io: Some(DiskIo::default()), ..window(stall()).window }, ..window(stall()) },
    ];
    for storage in quiet {
        assert_eq!(excuse(&stalled_window(), &storage, &log_stall(), None, None), None, "no window I/O: {storage:?}");
    }
    assert_eq!(
        excuse(&[], &window(stall()), &log_stall(), None, None),
        None,
        "a window that held its bar needs no excuse"
    );
    let slow = [breach("order_to_fill_us", "p99", 70_000.0, 35_975.0)];
    assert!(excuse(&slow, &window(block(50, 1, 4_096)), &log_stall(), None, None).is_some(), "a block of STALLED");
    assert_eq!(excuse(&slow, &window(block(49, 1, 4_096)), &log_stall(), None, None), None, "a block under STALLED");
}

/// A price's stamp waits on no sync, so its median is not excused even within the log's 1 ms median hold,
/// at its 1,000 µs bar.
#[test]
fn only_an_order_or_frame_tail_or_an_order_median_the_logs_holds_explain_is_excused() {
    let unexplained = [
        ("an order median past the log's median hold", breach("order_to_fill_us", "p50", 9_000.0, 7_195.0)),
        ("a price's median", breach("price_to_stamp_us", "p50", 1_900.0, 1_000.0)),
        ("the busy share", breach("sequencer_busy_share", "mean", 0.6, 0.5)),
        ("a price's stamp, which no sync holds", breach("price_to_stamp_us", "p999", 81_000.0, 50_000.0)),
        ("an order held past the bar and the log's hold", breach("order_to_fill_us", "p99", 276_000.0, 35_975.0)),
        ("a frame held past the bar and the log's hold", breach("stream_lag_ms", "p99", 385.0, 144.0)),
    ];
    for (case, extra) in unexplained {
        let mut breaches = stalled_window();
        breaches.push(extra);
        assert_eq!(excuse(&breaches, &window(stall()), &log_stall(), None, None), None, "{case}");
    }
    let within = [breach("order_to_fill_us", "p99", 275_900.0, 35_975.0), breach("stream_lag_ms", "p99", 383.0, 144.0)];
    assert!(
        excuse(&within, &window(stall()), &log_stall(), None, None).is_some(),
        "tails over their bars by just under the hold"
    );
}

/// Launch window 4 of PR #1819's first `dev-load` run: the probe blocked 201 ms over three I/Os of the
/// window's 3,989, while the order tails stood 353 ms over their bar and the batches' p999 at 400 ms. The
/// log's syncs held a batch longer than the probe's one write, and the tails sit within that hold.
fn launch_window_4() -> (Vec<Breach>, Storage) {
    let breaches = vec![
        breach("order_to_fill_us", "p99", 389_411.0, 36_250.0),
        breach("order_to_fill_us", "p999", 389_411.0, 145_000.0),
        breach("stream_lag_ms", "p99", 273.0, 145.0),
    ];
    (breaches, launch_window_storage(block(201, 3, 12_288)))
}

/// That window's disks, its probe's longest block `block` ending a second before the cut.
fn launch_window_storage(block: Block) -> Storage {
    let io = DiskIo { ops: 3_989, bytes: 106 << 20, flushes: 0 };
    let window = Waited { io_ms: Some(6_515.0), cpu_ms: Some(1_149.0), disk_io: Some(io) };
    let stalls = vec![Stall { block, ended_us_before_cut: 1_000_000 }];
    Storage { block, stalls, window, secs: 24.0, ..Storage::default() }
}

#[test]
fn a_window_whose_tails_sit_inside_the_logs_measured_sync_stall_is_excused() {
    let (breaches, storage) = launch_window_4();
    let why = excuse(&breaches, &storage, &held(400, 900), None, None).expect("the log held its batches 400 ms").reason;
    assert!(why.contains("blocked 201 ms") && why.contains("stalls it saw held a command up to 400 ms"), "{why}");
    // The tails stand past the probe's block, which bounded them before.
    assert_eq!(
        excuse(&breaches, &storage, &held(201, 900), None, None),
        None,
        "a hold no longer than the probe's block"
    );
}

#[test]
fn the_same_tails_with_fast_syncs_are_not_excused() {
    let (breaches, storage) = launch_window_4();
    assert_eq!(
        excuse(&breaches, &storage, &held(20, 900), None, None),
        None,
        "the log's syncs held nothing near the tails"
    );
    assert_eq!(excuse(&breaches, &storage, &held(352, 900), None, None), None, "an order tail 353 ms over its bar");
    // A hold under STALLED is no stall of the log's, even with every breach within it.
    let small = [breach("order_to_fill_us", "p99", 70_000.0, 36_250.0)];
    assert_eq!(excuse(&small, &storage, &held(49, 900), None, None), None, "a hold under STALLED");
    assert!(excuse(&small, &storage, &held(50, 900), None, None).is_some(), "a hold of STALLED");
    // The log's syncs alone excuse nothing: the host must show the storage stalled on its own.
    let busy = launch_window_storage(block(201, 3_000, 12_288));
    assert_eq!(
        excuse(&breaches, &busy, &held(400, 900), None, None),
        None,
        "disks working through a load over the block"
    );
}

/// Launch window 0 of the pull request run 51880962186, on slow disks: a 345 ms block of the probe's write over 2 of
/// the window's 2,924 I/Os, through which the log's syncs held a command up to 394 ms, the order and frame tails within
/// that hold, and the order median of 18,014 µs over its 6,840 bar by more than the log's median hold of 10.9 ms over
/// every sync.
fn degraded_window() -> (Vec<Breach>, Storage, Held) {
    let breaches = vec![
        breach("order_to_fill_us", "p50", 18_014.0, 6_840.0),
        breach("order_to_fill_us", "p99", 368_394.0, 34_200.0),
        breach("order_to_fill_us", "p999", 368_394.0, 136_800.0),
        breach("stream_lag_ms", "p99", 373.0, 137.0),
    ];
    let io = DiskIo { ops: 2_924, bytes: 30 << 20, flushes: 0 };
    let window = Waited { io_ms: Some(7_373.0), cpu_ms: Some(1_271.0), disk_io: Some(io) };
    let block = block(345, 2, 0);
    let stalls = vec![Stall { block, ended_us_before_cut: 1_000_000 }];
    let storage = Storage { block, stalls, window, secs: 24.0, ..Storage::default() };
    let (longest, median_any) = (Duration::from_millis(394), Duration::from_micros(10_900));
    (breaches, storage, Held { longest, median: Duration::ZERO, longest_any: longest, median_any, syncs: 1_252 })
}

/// The node's own times for a window's market orders, `ms`, as its histogram's buckets hold them.
fn node_times(ms: &[f64]) -> Histogram {
    let at = |bound: f64| ms.iter().filter(|ms| **ms / 1e3 <= bound).count() as u64;
    let buckets = MARKET_ORDER_BUCKETS.iter().chain(&[f64::INFINITY]).map(|bound| (*bound, at(*bound))).collect();
    Histogram { buckets, sum: ms.iter().sum::<f64>() / 1e3, count: ms.len() as u64 }
}

/// A slow pace excuses the order median by the log's median hold over every sync and the generator's lateness, or else
/// by the node's own median for its filled market orders, against the bar and the hold, which that median includes,
/// read at the highest bucket bound at or below their sum. In the degraded window the median stands 274 µs past its
/// bar and hold, so a lateness of 274 µs excuses it and one of 273 µs does not. The node's bound is 17.5 ms of the
/// 17,740 µs the bar and the hold reach, so half the node's orders within 17.5 ms excuse the client's 18,014 µs, and
/// half within 17.6 ms, within the bar and the hold but not surely, do not. The stall explains the tails. With no
/// stall, the pace excuses the median alone, holds no tail, and covers no neighbour.
#[test]
fn a_slow_pace_excuses_the_order_median_by_the_generators_lateness_or_the_nodes_own_median() {
    let (breaches, storage, held) = degraded_window();
    let slow = |median_ms| {
        let node = node_times(&[12.0, 13.0, 14.0, 15.0, median_ms, 30.0, 40.0, 50.0, 60.0, 70.0]);
        Slow { hold: held.median_any, lateness: Duration::ZERO, node, ..Slow::default() }
    };
    let (within, past) = (slow(17.5), slow(17.6));
    assert_eq!(within.node_bound_us(6_840.0), 17_740.0);
    assert_eq!(excuse(&breaches, &storage, &held, None, None), None, "the stall explains the tails and not the median");
    let excused = excuse(&breaches, &storage, &held, Some(&within), None).expect("the node's median within the bound");
    let reason = &excused.reason;
    assert!(excused.stalled && reason.contains("blocked 345 ms") && reason.ends_with("hold of 10.9 ms"), "{reason}");
    assert!(!reason.contains("at the median over"), "the stall did not explain the median: {reason}");
    assert_eq!(excuse(&breaches, &storage, &held, Some(&past), None), None, "a median its buckets do not show within");
    let untimed = Slow { hold: held.median_any, ..Slow::default() };
    assert_eq!(excuse(&breaches, &storage, &held, Some(&untimed), None), None, "no market order the node timed");
    assert_eq!(
        decide(&breaches, Some(&storage), &held, Some(&within), None),
        [Rule::Node, Rule::Stall, Rule::Stall, Rule::Stall]
    );
    // The generator's lateness reaches the median first, whatever the node's median.
    let late = |us| Slow { lateness: Duration::from_micros(us), ..past.clone() };
    assert_eq!(late(274).bound_us(6_840.0), 18_014.0);
    assert_eq!(decide(&breaches[..1], Some(&storage), &held, Some(&late(274)), None), [Rule::Lateness]);
    let lateness =
        excuse(&breaches, &storage, &held, Some(&late(274)), None).expect("within the bar, hold and lateness");
    assert!(lateness.reason.ends_with("median lateness of 0.3 ms"), "{lateness:?}");
    assert_eq!(
        excuse(&breaches, &storage, &held, Some(&late(273)), None),
        None,
        "a microsecond past, the node's not within"
    );
    let refused = describe_decided(&breaches, &decide(&breaches, Some(&storage), &held, Some(&past), None));
    let line =
        "[order_to_fill_us:p50=none order_to_fill_us:p99=stall order_to_fill_us:p999=stall stream_lag_ms:p99=stall]";
    assert_eq!(refused, line);
    assert_eq!(decide(&breaches, None, &held, None, None), [Rule::Unexplained; 4], "no probe, no pace");
    let tails = excuse(&breaches[1..], &storage, &held, Some(&within), None).expect("the stall alone").reason;
    assert!(!tails.contains("served each I/O slowly"), "a pace that excused nothing is not named: {tails}");
    // A stall that explains none of the window's breaches does not make the pace's excuse a stall's.
    let paced = excuse(&breaches[..1], &storage, &held, Some(&within), None).expect("the median by the pace");
    assert!(!paced.stalled && !paced.reason.contains("probe"), "{paced:?}");
    let quiet = Storage { stalls: Vec::new(), ..storage };
    let alone = excuse(&breaches[..1], &quiet, &held, Some(&within), None).expect("the median alone");
    assert!(!alone.stalled && alone.reason.starts_with("the disks served each I/O slowly"), "{alone:?}");
    assert_eq!(excuse(&breaches, &quiet, &held, Some(&within), None), None, "a slow pace holds no tail");
    let others = [
        breach("price_to_stamp_us", "p50", 1_100.0, 1_000.0),
        breach("stream_lag_ms", "p99", 138.0, 137.0),
        breach("order_to_fill_us", "p99", 34_201.0, 34_200.0),
        breach("order_to_fill_us", "p999", 136_801.0, 136_800.0),
    ];
    for other in others {
        assert_eq!(excuse(std::slice::from_ref(&other), &quiet, &held, Some(&within), None), None, "{other:?}");
    }
}

/// Ten-times window 4 of the ready run 52734047866, on slow disks: a 411 ms block of the probe's write over 2 of the
/// window's 4,544 I/Os, through which the log's syncs held a command up to 537 ms, and 3.7 ms at the median over every
/// sync. The client's order median of 29,289 µs and its tails of 691 and 900 ms stood past their bars and that hold.
fn ten_times_window_4() -> (Vec<Breach>, Storage, Held) {
    let breaches = vec![
        breach("order_to_fill_us", "p50", 29_289.0, 7_850.0),
        breach("order_to_fill_us", "p99", 691_439.0, 39_250.0),
        breach("order_to_fill_us", "p999", 899_625.0, 157_000.0),
        breach("stream_lag_ms", "p99", 427.0, 157.0),
    ];
    let io = DiskIo { ops: 4_544, bytes: 49 << 20, flushes: 0 };
    let window = Waited { io_ms: Some(8_499.0), cpu_ms: Some(1_874.0), disk_io: Some(io) };
    let block = block(411, 2, 0);
    let stalls = vec![Stall { block, ended_us_before_cut: 1_000_000 }];
    let storage = Storage { block, stalls, window, secs: 24.0, ..Storage::default() };
    let (longest, median_any) = (Duration::from_millis(537), Duration::from_micros(3_700));
    (breaches, storage, Held { longest, median: Duration::ZERO, longest_any: longest, median_any, syncs: 2_040 })
}

/// In a window whose storage stalled on its own, a slow pace excuses an order tail whose node's own tail stands within
/// the tail's bar and the log's longest hold through the stalls, read at the highest bucket bound at or below their
/// sum: 0.55 s for the p99 and 0.65 s for the p999 of ten-times window 4. Its node's median of 10.2 ms reads within the
/// bar and the median hold, 11,550 µs, at the 11.5 ms bound. With the node's slowest order past 0.65 s, or with no
/// stall, the tails are not excused, and the window is not.
#[test]
fn a_slow_pace_in_a_stalled_window_excuses_an_order_tail_by_the_nodes_own_tail() {
    let (breaches, storage, held) = ten_times_window_4();
    let slow = |slowest_ms: f64| {
        let mut ms = vec![10.2; 120];
        ms.extend([30.0; 76].iter().chain(&[400.0, 400.0, 500.0, slowest_ms]));
        Slow { hold: held.median_any, lateness: Duration::ZERO, node: node_times(&ms), ..Slow::default() }
    };
    let (within, past) = (slow(600.0), slow(700.0));
    assert_eq!(
        decide(&breaches, Some(&storage), &held, Some(&within), None),
        [Rule::Node, Rule::Node, Rule::Node, Rule::Stall]
    );
    let excused = excuse(&breaches, &storage, &held, Some(&within), None).expect("the node's own median and tails");
    let reason = &excused.reason;
    assert!(excused.stalled && reason.contains("blocked 411 ms"), "{reason}");
    assert!(reason.ends_with("longest hold of 537 ms through the storage's stalls"), "{reason}");
    assert!(reason.contains("own median for its market orders"), "{reason}");
    let refused = decide(&breaches, Some(&storage), &held, Some(&past), None);
    assert_eq!(refused, [Rule::Node, Rule::Node, Rule::Unexplained, Rule::Stall], "the p999 past 0.65 s");
    assert_eq!(excuse(&breaches, &storage, &held, Some(&past), None), None);
    let quiet = Storage { stalls: Vec::new(), ..storage };
    let unstalled = decide(&breaches, Some(&quiet), &held, Some(&within), None);
    assert_eq!(unstalled, [Rule::Node, Rule::Unexplained, Rule::Unexplained, Rule::Unexplained], "no stall");
    let unpaced = decide(&breaches, Some(&storage), &held, None, None);
    assert_eq!(unpaced, [Rule::Unexplained, Rule::Unexplained, Rule::Unexplained, Rule::Stall], "no slow pace");
}

/// A pace is slow only when the disks waited `SLOW_IO` or more for each I/O and the node wrote no more for each
/// command than `NODE_BYTES_PER_COMMAND`, as in the degraded window's 2.521 ms and 1,542 bytes.
#[test]
fn a_pace_is_slow_only_on_slow_disks_with_the_node_writing_no_more_than_a_passing_run() {
    let pace = |wait_us: Option<u64>, bytes: Option<f64>| Pace {
        io_wait_per_io: wait_us.map(Duration::from_micros),
        bytes_per_command: bytes,
    };
    assert!(pace(Some(2_521), Some(1_542.0)).slow());
    assert!(pace(Some(500), Some(3_400.0)).slow(), "at both thresholds");
    let refused = [
        ("a wait under SLOW_IO", pace(Some(499), Some(1_542.0))),
        ("more bytes than a passing run", pace(Some(2_521), Some(3_401.0))),
        ("no probe", pace(None, Some(1_542.0))),
        ("no count of the node's bytes", pace(Some(2_521), None)),
    ];
    for (case, pace) in refused {
        assert!(!pace.slow(), "{case}");
    }
}

/// A window over which the node sequenced `commands` and wrote `written_bytes`.
fn node(commands: f64, written_bytes: Option<u64>) -> Delta {
    let idle = Snapshot::take(&Metrics::new());
    Delta { commands, written_bytes, ..idle.since(&idle) }
}

/// A window's pace is the host's storage wait over the I/O its disks completed, as in launch window 1 of the rerun on
/// main's nightly run 51291281458 (9,111 ms over 3,329 I/Os), and the node's bytes over its commands; a window whose
/// disks completed no I/O, or whose node sequenced no command, has none of the figure.
#[test]
fn a_windows_pace_is_its_storage_wait_an_io_and_the_nodes_bytes_a_command() {
    let io = DiskIo { ops: 3_329, bytes: 34 << 20, flushes: 0 };
    let storage =
        Storage { window: Waited { io_ms: Some(9_111.0), cpu_ms: None, disk_io: Some(io) }, ..Storage::default() };
    let pace = Pace::of(Some(&storage), &node(5_000.0, Some(40_000_000)));
    // A `Duration` holds whole nanoseconds.
    let wait_ms = pace.io_wait_per_io.expect("a wait and I/Os").as_secs_f64() * 1e3;
    assert!((wait_ms - 9_111.0 / 3_329.0).abs() < 1e-5 && pace.bytes_per_command == Some(8_000.0), "{pace:?}");
    assert_eq!(describe_pace(&pace), "[io_wait_per_io_ms=2.737 node_bytes_per_command=8000]");
    let idle = Storage { window: Waited { disk_io: Some(DiskIo { ops: 0, ..io }), ..storage.window }, ..storage };
    let quiet = Pace::of(Some(&idle), &node(0.0, Some(40_000_000)));
    assert_eq!(quiet, Pace::default(), "no I/O completed and no command sequenced");
    assert_eq!(describe_pace(&quiet), "[io_wait_per_io_ms=n/a node_bytes_per_command=n/a]");
    // A host with no probe still counts the node's bytes.
    let unprobed = Pace::of(None, &node(5_000.0, Some(40_000_000)));
    assert_eq!(unprobed, Pace { io_wait_per_io: None, bytes_per_command: Some(8_000.0) });
}

/// The node places each stall the probe saw on its own clock by when its write ended, and only those over
/// which the disks stalled on their own: a block under STALLED, or one with a flush, gives none.
#[test]
fn a_stall_is_placed_on_the_nodes_clock_and_only_one_the_storage_stalled_on_its_own_counts() {
    let cut = Instant::now() + Duration::from_secs(60);
    let at = |ms: u64| cut - Duration::from_millis(ms);
    assert_eq!(stalled_at(&window(stall()), cut), [(at(1_240), at(1_000))], "240 ms ending a second before the cut");
    let flushed = Block {
        host: Waited { disk_io: Some(DiskIo { flushes: 1, ops: 3, bytes: 12_288 }), ..stall().host },
        ..stall()
    };
    let refused = [block(49, 1, 4_096), flushed];
    for block in refused {
        assert!(stalled_at(&window(block), cut).is_empty(), "{block:?}");
    }
    let two = Storage {
        stalls: vec![Stall { block: block(49, 1, 4_096), ended_us_before_cut: 0 }, window(stall()).stalls[0]],
        ..window(stall())
    };
    assert_eq!(stalled_at(&two, cut).len(), 1, "the stall the storage stalled on its own over");
}

/// A median over its bar is the storage's only when the log alone held over half the window's orders past
/// it, and only by as much as it held them, as on PR #1819's third `dev-load` run, whose medians stood up
/// to 23,043 µs over 6,855 beside the tails a stall holds.
#[test]
fn a_median_is_excused_only_by_what_the_log_held_over_half_the_window() {
    let (mut breaches, storage) = launch_window_4();
    breaches.push(breach("order_to_fill_us", "p50", 10_516.0, 6_525.0));
    let why =
        excuse(&breaches, &storage, &held(400, 101_000), None, None).expect("the log held most of the window").reason;
    assert!(why.ends_with(", 101.0 ms at the median over the window"), "{why}");
    // Under half the window's orders waited past the bar on the log: what slowed the rest is not its.
    assert_eq!(excuse(&breaches, &storage, &held(400, 6_524), None, None), None, "a median hold just under the bar");
    let at_bar = held(400, 6_525);
    let median = |figure| {
        let (mut breaches, _) = launch_window_4();
        breaches.push(breach("order_to_fill_us", "p50", figure, 6_525.0));
        excuse(&breaches, &storage, &at_bar, None, None)
    };
    assert!(median(13_050.0).is_some(), "over its bar by the median hold");
    assert_eq!(median(13_051.0), None, "over its bar by more than the median hold");
}

#[test]
fn a_block_is_the_writes_time_less_the_schedulers() {
    let took = Duration::from_millis(300);
    // A request held in the thread's plug while it waited for a CPU counts as that wait.
    assert_eq!(blocked(took, Some(40_000_000)), Duration::from_millis(260), "the time on and for a CPU");
    assert_eq!(blocked(took, Some(300_000_000)), Duration::ZERO, "a write spent waiting for a CPU");
    assert_eq!(blocked(took, Some(400_000_000)), Duration::ZERO, "counts past the write's time");
    assert_eq!(blocked(took, None), Duration::ZERO, "no counts, no block");
}

/// A window whose samples were begun at `begun` and taken by `cut` takes the longest block of the
/// writes that ended `MARGIN` or more before `begun`, keeps one that ended after the cut for the next
/// window, and drops one that ended in between, whose orders and frames may have landed on either side.
#[test]
fn a_window_counts_each_block_in_the_window_its_write_ended_in() {
    let shared = Shared::new(BTreeSet::new(), Instant::now());
    let epoch = shared.blocks.lock().expect("the blocks").since;
    let at = |ms: u64| epoch + Duration::from_millis(ms);
    let (early, late, taking, next) = (block(240, 3, 0), block(300, 3, 0), block(500, 3, 0), block(60, 1, 0));
    // The samples are begun at 24 s and taken 300 ms later.
    let (begun, cut) = (at(24_000), at(24_300));
    shared.record(block(30, 1, 0), at(1_000));
    shared.record(early, at(10_000));
    shared.record(late, at(23_950));
    shared.record(taking, at(24_150));
    shared.record(next, at(24_310));
    let first = shared.take(begun, cut, Waits::default()).block;
    assert_eq!(first, early, "the blocks within MARGIN of the samples and while they were taken count in neither");
    shared.record(block(400, 1, 0), at(24_200));
    assert_eq!(
        shared.take(at(48_300), at(48_400), Waits::default()).block,
        next,
        "a block recorded after the cut it ended before counts in none"
    );
}

/// The median and the count of slow blocks come from the blocks that count in the window, and are
/// reported in its line without changing what excuses it.
#[test]
fn a_window_reports_the_median_block_and_how_many_were_slow() {
    let shared = Shared::new(BTreeSet::new(), Instant::now());
    let epoch = shared.blocks.lock().expect("the blocks").since;
    let at = |ms: u64| epoch + Duration::from_millis(ms);
    // Five counted blocks of 2, 3, 49, 50 and 183 ms: the median is the middle one, two are slow.
    for (ms, ended) in [(183, 1_000), (3, 2_000), (50, 3_000), (2, 4_000), (49, 5_000)] {
        shared.record(block(ms, 1, 0), at(ended));
    }
    // One ended within MARGIN of the samples and one after the cut, which count in no such figure.
    shared.record(block(900, 1, 0), at(23_950));
    shared.record(block(900, 1, 0), at(24_310));
    let reading = shared.take(at(24_000), at(24_300), Waits::default());
    assert_eq!(reading.block.blocked, Duration::from_millis(183));
    assert_eq!((reading.median, reading.slow), (Duration::from_millis(49), 2));
    // The two of STALLED or more, each with how long before the 24,300 ms cut its write ended.
    let stalls: Vec<(u128, u64)> =
        reading.stalls.iter().map(|stall| (stall.block.blocked.as_millis(), stall.ended_us_before_cut)).collect();
    assert_eq!(stalls, [(183, 23_300_000), (50, 21_300_000)]);
    let line = describe(Some(&reading));
    assert!(line.starts_with("[blocked_ms=183 median_ms=49.0 slow_blocks=2 "), "{line}");
    assert_eq!(describe(None), "n/a");
    // The 900 ms block kept past the cut counts here with three more, so the count is even: the median is
    // the upper of the two middle blocks, 30 ms and not 20, and one block is slow. No blocks give none.
    for (ms, ended) in [(10, 25_000), (20, 26_000), (30, 27_000)] {
        shared.record(block(ms, 1, 0), at(ended));
    }
    let even = shared.take(at(48_000), at(48_300), Waits::default());
    assert_eq!((even.median, even.slow), (Duration::from_millis(30), 1));
    let none = shared.take(at(72_000), at(72_300), Waits::default());
    assert_eq!((none.median, none.slow), (Duration::ZERO, 0));
    let breaches = [breach("order_to_fill_us", "p99", 70_000.0, 35_975.0)];
    let wide = Storage { median: Duration::from_millis(40), slow: 9, ..window(stall()) };
    assert_eq!(
        excuse(&breaches, &wide, &log_stall(), None, None),
        excuse(&breaches, &window(stall()), &log_stall(), None, None),
        "the figures excuse nothing"
    );
}

#[test]
fn a_cut_takes_what_the_disks_did_since_the_last_cut() {
    let shared = Shared::new(BTreeSet::new(), Instant::now());
    let host = |ops, bytes, flushes| Waits { io_us: None, cpu_us: None, disks: Some(Disks { ops, bytes, flushes }) };
    let start = shared.blocks.lock().expect("the blocks").since;
    let first = shared.take(start, start + Duration::from_secs(24), host(1_000, 10_000, 5));
    assert_eq!(first.secs, 24.0);
    let second = shared.take(start, start + Duration::from_secs(48), host(8_200, 82_000, 7));
    let io = DiskIo { ops: 7_200, bytes: 72_000, flushes: 2 };
    assert_eq!((second.window.disk_io, second.secs), (Some(io), 24.0), "the delta since the first cut");
}

#[test]
fn a_threads_scheduled_time_is_its_time_on_a_cpu_and_waiting_for_one() {
    assert_eq!(on_cpu_and_queued_ns("1500 250 7\n"), Some(1_750));
    assert_eq!(on_cpu_and_queued_ns("1500\n"), None);
    assert_eq!(on_cpu_and_queued_ns(""), None);
    // CI's Linux runners must count a thread's time, or the probe would never run and no stall of
    // their storage could be excused.
    if cfg!(target_os = "linux") {
        let (before, spinning) = (scheduled_ns().expect("Linux reports a thread's schedstat"), Instant::now());
        while scheduled_ns().expect("again") == before {
            assert!(spinning.elapsed() < Duration::from_secs(2), "the thread's time on a CPU never grew");
        }
    }
}

mod stages;
mod sync;
