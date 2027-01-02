use super::*;
use crate::load_scenario::host::{DiskIo, Disks};

#[test]
fn a_histogram_is_read_from_the_nodes_encoding_and_judged_at_its_bounds() {
    let metrics = Metrics::new();
    let waited = &metrics.latency.price_to_stamp;
    (0..50).for_each(|_| waited.observe(0.000_5));
    (0..49).for_each(|_| waited.observe(0.005));
    waited.observe(0.5);
    metrics.fills.get_or_create(&crate::metrics::MarketLabel { market: 1 }).inc_by(3);
    metrics.fills.get_or_create(&crate::metrics::MarketLabel { market: 2 }).inc_by(4);
    let (histograms, counters) = parse(&metrics.encode());
    let h = &histograms[PRICE_TO_STAMP];
    assert_eq!((h.count, h.buckets.len()), (100, 17), "{h:?}");
    assert!((h.sum - 0.770).abs() < 1e-9, "{}", h.sum);
    assert_eq!(counters["engine_fills_total"], 7.0, "a counter sums over its labels");
    assert!(h.within(0.5, 0.001), "50 of 100 within a millisecond holds the median there");
    assert!(!h.within(0.51, 0.001));
    assert!(h.within(0.99, 0.01) && !h.within(0.999, 0.01));
    // The 50th of 100 observations is the last in the bucket up to half a millisecond.
    assert!((h.quantile(0.5) - 0.000_5).abs() < 1e-12, "{}", h.quantile(0.5));
    assert!((h.quantile(0.995) - 0.375).abs() < 1e-9, "halfway into the bucket from 0.25 s to 0.5 s");
    let earlier = h.clone();
    waited.observe(0.000_5);
    let (histograms, _) = parse(&metrics.encode());
    let since = histograms[PRICE_TO_STAMP].since(&earlier);
    assert_eq!((since.count, since.buckets[4].1, since.buckets[3].1), (1, 1, 1), "{since:?}");
}

#[test]
fn a_leg_that_measured_nothing_or_was_refused_is_named_unmeasured() {
    let metrics = Metrics::new();
    let before = Snapshot::take(&metrics);
    metrics.latency.price_to_stamp.observe(0.000_1);
    let node = Snapshot::take(&metrics).since(&before);
    let filled = Quantiles { count: 1, p50: 1, p99: 1, p999: 1, max: 1 };
    let clean = Figures { order_to_fill_us: filled, ..Figures::default() };
    assert!(unmeasured(&clean, &node).is_empty());
    for (gap, figures) in [
        ("refused", Figures { refused: 1, ..clean.clone() }),
        ("unanswered", Figures { unanswered: 1, ..clean.clone() }),
        ("filled", Figures { order_to_fill_us: Quantiles::default(), ..clean.clone() }),
        ("took no frame", Figures { silent_subscribers: 1, ..clean.clone() }),
        ("ended", Figures { disconnects: 1, ..clean.clone() }),
        ("last commands", Figures { behind_subscribers: 1, ..clean.clone() }),
    ] {
        let gaps = unmeasured(&figures, &node);
        assert!(gaps.len() == 1 && gaps[0].contains(gap), "{gap}: {gaps:?}");
    }
    let idle = Snapshot::take(&metrics);
    assert_eq!(unmeasured(&clean, &idle.since(&idle)), ["no price stamped"]);
}

/// One 429 in 11,114 requests, as a screening slot's share gives when a trader's requests bunch, leaves a
/// leg measured; more than a thousandth of them, or any refusal that is not a 429, does not.
#[test]
fn a_leg_answered_429_now_and_then_is_measured_and_one_refused_otherwise_is_not() {
    let metrics = Metrics::new();
    let before = Snapshot::take(&metrics);
    metrics.latency.price_to_stamp.observe(0.000_1);
    let node = Snapshot::take(&metrics).since(&before);
    let filled = Quantiles { count: 1, p50: 1, p99: 1, p999: 1, max: 1 };
    let leg = |sent: u64, limited: u64, other: u64| Figures {
        order_to_fill_us: filled,
        sent: [("market".to_owned(), sent)].into(),
        replies: [("market_429".to_owned(), limited), ("market_200".to_owned(), sent - limited - other)].into(),
        refused: limited + other,
        ..Figures::default()
    };
    assert!(unmeasured(&leg(11_114, 1, 0), &node).is_empty());
    assert!(unmeasured(&leg(11_114, 12, 0), &node).is_empty(), "a thousandth, rounded up");
    let over = unmeasured(&leg(11_114, 13, 0), &node);
    assert!(over.len() == 1 && over[0].contains("13 of 11114 requests answered 429"), "{over:?}");
    let other = unmeasured(&leg(11_114, 1, 1), &node);
    assert!(other.len() == 1 && other[0].starts_with("1 requests refused"), "{other:?}");
    // A 200 carrying a `screening_capacity` rejection is the same answer, counted in the same thousandth.
    let rejected = |sent: u64, capacity: u64| Figures {
        order_to_fill_us: filled,
        sent: [("close_all".to_owned(), sent)].into(),
        replies: [
            ("close_all_200_rejected_screening_capacity".to_owned(), capacity),
            ("close_all_200".to_owned(), sent - capacity),
        ]
        .into(),
        refused: capacity,
        ..Figures::default()
    };
    assert!(unmeasured(&rejected(11_114, 1), &node).is_empty());
    assert_eq!(unmeasured(&rejected(11_114, 13), &node).len(), 1, "over a thousandth");
    let access = Figures {
        refused: 1,
        replies: [("close_all_200_rejected_access".to_owned(), 1)].into(),
        ..rejected(11_114, 0)
    };
    assert!(unmeasured(&access, &node)[0].starts_with("1 requests refused"), "any other rejection is a gap");
    assert_eq!(unmeasured(&leg(1_159, 2, 0), &node), Vec::<String>::new());
    assert_eq!(unmeasured(&leg(1_159, 3, 0), &node).len(), 1);
}

#[test]
fn a_window_prints_its_batch_and_request_medians_batch_tails_busy_share_and_host_waits() {
    let metrics = Metrics::new();
    let earlier = Snapshot::take(&metrics);
    metrics.batch_seconds.observe(0.25);
    metrics.latency.request.observe(0.003);
    let window = Snapshot::take(&metrics).since(&earlier);
    let window = Delta { busy_share: 0.5, host: Waited { io_ms: Some(12.0), ..Waited::default() }, ..window };
    // Each batch quantile is interpolated within the bucket from 0.2048 s to 0.4096 s, as Prometheus does, and the
    // request median within the bucket from 2.5 ms to 5 ms.
    assert_eq!(
        window_figures(&window),
        "batch_p50_us=307200 batch_p99_us=407552 batch_p999_us=409395 request_p50_us=3750 busy_share=0.500 \
         host_io_wait_ms=12 host_cpu_wait_ms=n/a host_disk_io=n/a"
    );
}

/// A window's order figures give each term of its excuse, excused or not: the client's median of 18,014 µs, as in the
/// degraded launch window `storage`'s tests take, beside the generator's times before each order's write, the most the
/// bar, the log's median hold of 10.9 ms and the lateness excuse it to, and the node's own median for its filled
/// market orders, 16,250 µs where its three orders replied between 16 and 16.5 ms, so 1,764 µs of the client's median
/// was outside the node, and the most the node's median may stand at: the bar and the hold. That median is surely
/// within 16.5 ms and not surely within less. The node's own tails follow.
#[test]
fn a_windows_order_figures_give_every_term_of_its_excuse() {
    let metrics = Metrics::new();
    let earlier = Snapshot::take(&metrics);
    (0..3).for_each(|_| metrics.latency.market_order.observe(0.016_5));
    metrics.latency.request.observe(0.003);
    let window = Snapshot::take(&metrics).since(&earlier);
    let quantile = |p50| Quantiles { count: 400, p50, ..Quantiles::default() };
    let (order_to_fill_us, order_lateness_us, order_to_write_us) = (quantile(18_014), quantile(274), quantile(1_200));
    let figures = Figures { order_to_fill_us, order_lateness_us, order_to_write_us, ..Figures::default() };
    let (hold, lateness) = (Duration::from_micros(10_900), Duration::from_micros(274));
    let slow = Slow { hold, lateness, node: window.market_order.clone(), ..Slow::default() };
    let bar = order_to_fill_bars()[0];
    assert_eq!(
        order_figures(&figures, &window, &slow),
        format!(
            "[p50_us=18014 bar_us={bar} lateness_p50_us=274 to_write_p50_us=1200 slow_bound_us={} node_p50_us=16250 \
             node_orders=3 client_minus_node_us=1764 node_bound_us={} node_p99_us=16495 node_p999_us={:.0}]",
            bar + 11_174,
            bar + 10_900,
            window.market_order.quantile(0.999) * 1e6
        )
    );
    let node = &window.market_order;
    assert!(node.surely_within(0.5, 0.016_5) && !node.surely_within(0.5, 0.016_4), "{node:?}");
    assert!(!Histogram::default().surely_within(0.5, 1.0), "no orders timed");
}

/// A launch-flow window of some 3,000 batches with one 250 ms sync stall, which breaks the 25 ms
/// order-to-fill p99 bar with the one order it catches: the 32 batches formed while the sync is held
/// wait from 250 ms down to nothing. The p999 names the stall, and the p99 stays under the bar.
#[test]
fn a_windows_batch_p999_names_one_sync_stall_its_p99_misses() {
    let metrics = Metrics::new();
    let earlier = Snapshot::take(&metrics);
    (0..3_000).for_each(|_| metrics.batch_seconds.observe(0.000_5));
    (0..32).for_each(|formed| metrics.batch_seconds.observe(0.25 * f64::from(32 - formed) / 32.0));
    let window = Snapshot::take(&metrics).since(&earlier);
    let printed = |name: &str| -> f64 {
        let line = window_figures(&window);
        let field = line.split(' ').find_map(|field| field.strip_prefix(name)).expect("printed");
        field.parse().expect("a figure")
    };
    let bar_us = ORDER_TO_FILL_US[1] as f64;
    assert!(printed("batch_p99_us=") < bar_us, "p99 {} misses the stall", printed("batch_p99_us="));
    assert!(printed("batch_p999_us=") > 200_000.0, "p999 {} names the stall", printed("batch_p999_us="));
}

#[test]
fn a_snapshot_delta_carries_what_the_hosts_waits_grew_by() {
    let disks = |ops, bytes, flushes| Some(Disks { ops, bytes, flushes });
    let earlier = Snapshot {
        waits: Waits { io_us: Some(1_000), cpu_us: Some(2_000), disks: disks(10, 4_096, 3) },
        ..Snapshot::take(&Metrics::new())
    };
    let later = Snapshot {
        waits: Waits { io_us: Some(51_000), cpu_us: Some(2_500), disks: disks(15, 8_192, 4) },
        ..earlier.clone()
    };
    let disk_io = Some(DiskIo { ops: 5, bytes: 4_096, flushes: 1 });
    assert_eq!(later.since(&earlier).host, Waited { io_ms: Some(50.0), cpu_ms: Some(0.5), disk_io });
    // And what the process wrote between them, where both counted it.
    let (from, to) =
        (Snapshot { written_bytes: Some(4_096), ..earlier }, Snapshot { written_bytes: Some(20_480), ..later });
    assert_eq!(to.since(&from).written_bytes, Some(16_384));
    assert_eq!(Snapshot { written_bytes: None, ..to }.since(&from).written_bytes, None, "a snapshot with no count");
}

/// The bytes a process wrote come from its `/proc/self/io`'s `write_bytes`, which every Linux runner reports.
#[test]
fn a_process_reports_the_bytes_it_wrote() {
    let io = "rchar: 9500\nwchar: 4096\nsyscr: 12\nsyscw: 3\nread_bytes: 8192\nwrite_bytes: 12288\ncancelled_write_bytes: 0\n";
    assert_eq!(write_bytes(io), Some(12_288));
    assert_eq!(write_bytes("rchar: 9500\n"), None, "no write_bytes line");
    if cfg!(target_os = "linux") {
        assert!(Snapshot::take(&Metrics::new()).written_bytes.is_some(), "Linux reports a process's written bytes");
    }
}

#[test]
fn cpu_time_reads_both_platforms_formats() {
    assert_eq!(cpu_seconds("1:02.50"), 62.5);
    assert_eq!(cpu_seconds("01:01:02"), 3_662.0);
    assert_eq!(cpu_seconds("1-00:00:01"), 86_401.0);
}

#[test]
fn a_loaded_runner_may_miss_a_tail_but_never_the_median() {
    let tail = Breach { budget: "order_to_fill_us", quantile: "p99", figure: 30_000.0, bar: 25_000.0 };
    let median = Breach { budget: "price_to_stamp_us", quantile: "p50", figure: 2_000.0, bar: 1_000.0 };
    let windows = vec![vec![tail.clone()], vec![tail.clone()], vec![], vec![], vec![]];
    assert!(tolerate(&windows, 2).is_empty());
    let windows = vec![vec![tail.clone()], vec![tail.clone()], vec![tail.clone()], vec![], vec![]];
    assert_eq!(tolerate(&windows, 2).len(), 1);
    let windows = vec![vec![median], vec![], vec![], vec![], vec![]];
    assert_eq!(tolerate(&windows, 2).len(), 1, "a median over its bar in one window fails");
}

/// A window's figures give each stage's median and p99 and the time outside the disk's stages, and mark the stages
/// a slow disk lengthens. Each of 8 orders spends 5 ms in every stage but the sync, which takes 3 ms. The orders take
/// 38 ms in the API, so 30 ms of each is outside the sync and the wait for the log.
#[test]
fn a_windows_stages_print_each_stage_and_the_nodes_own_time() {
    use crate::metrics::stages::{OrderStages, OrderTrace};
    let metrics = Metrics::new();
    let earlier = Snapshot::take(&metrics);
    for _ in 0..8 {
        let base = Instant::now();
        let at = |ms| base + Duration::from_millis(ms);
        let trace = OrderTrace::new();
        trace.picked(at(10));
        trace.staged(at(15));
        trace.synced(at(18));
        trace.replied(at(23));
        let stages =
            OrderStages { admitted: base, submitted: at(5), trace, received: at(28), viewed: at(33), durable: at(38) };
        metrics.latency.stages.observe(&stages, Duration::from_millis(38));
    }
    let window = Snapshot::take(&metrics).since(&earlier);
    assert_eq!(window.stages.len(), STAGES.len());
    assert_eq!(window.own.count, 8);
    assert_eq!(
        stage_figures(&window),
        "[p50/p99_us admission=4500/4990 queue=4500/4990 batch=4500/4990 sync*=2750/2995 release=4500/4990 \
         deliver=4500/4990 view=4500/4990 durable*=4500/4990 own=29500/29990]"
    );
}

/// A stage that takes tens of microseconds is read in a bucket of its own, not a half millisecond bucket.
#[test]
fn a_stage_of_microseconds_is_read_below_the_first_market_order_bucket() {
    use crate::metrics::stages::{OrderStages, OrderTrace};
    let metrics = Metrics::new();
    let earlier = Snapshot::take(&metrics);
    let base = Instant::now();
    let us = Duration::from_micros;
    let trace = OrderTrace::new();
    trace.picked(base + us(40));
    trace.staged(base + us(80));
    trace.synced(base + us(120));
    trace.replied(base + us(160));
    let stages = OrderStages {
        admitted: base,
        submitted: base,
        trace,
        received: base + us(200),
        viewed: base + us(240),
        durable: base + us(240),
    };
    metrics.latency.stages.observe(&stages, us(250));
    let window = Snapshot::take(&metrics).since(&earlier);
    let queue = window.stages[1].quantile(0.5);
    assert!(queue > 0.0 && queue <= 0.000_05, "40 µs reads in the 50 µs bucket, not a half millisecond: {queue}");
}
