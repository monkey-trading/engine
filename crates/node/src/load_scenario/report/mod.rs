//! The node's side of each leg's figures: its metrics read before and after, as an operator's
//! Prometheus reads them, the CPU and resident memory of the process, which holds the node, the venue
//! stand-ins and the screening source, the host's storage and CPU waits and its disks' I/O, and the
//! leg judged against #904's launch bar together with what the generator saw.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::common::rerun::{scale, scaled};
use crate::load_scenario::host::{Waited, Waits};
use crate::load_scenario::plan::{
    BUSY_SHARE, Figures, ORDER_TO_FILL_US, PRICE_TO_STAMP_S, Quantiles, STREAM_LAG_P99_MS,
};
use crate::load_scenario::storage::Slow;
use crate::metrics::Metrics;
use crate::metrics::stages::STAGES;

/// The histograms the report reads, by their exported names.
const PRICE_TO_STAMP: &str = "engine_price_to_stamp_seconds";
const REQUEST: &str = "engine_api_request_seconds";
const MARKET_ORDER: &str = "engine_api_market_order_seconds";
/// The histogram of a market order's time outside the stages that a slow disk lengthens.
const OWN: &str = "engine_api_market_order_own_seconds";
const STREAM_LAG: &str = "engine_stream_lag_seconds";
const BATCH: &str = "engine_sequencer_batch_seconds";
/// Every budget of the launch bar `judge` holds a leg to, by name and quantile.
pub(super) const BUDGETS: [(&str, &str); 8] = [
    ("order_to_fill_us", "p50"),
    ("order_to_fill_us", "p99"),
    ("order_to_fill_us", "p999"),
    ("price_to_stamp_us", "p50"),
    ("price_to_stamp_us", "p99"),
    ("price_to_stamp_us", "p999"),
    ("stream_lag_ms", "p99"),
    ("sequencer_busy_share", "mean"),
];
/// The counters it reads.
const BUSY: &str = "engine_sequencer_busy_seconds_total";
const COMMANDS: &str = "engine_commands_total";

/// A histogram's cumulative counts at each bucket bound, its sum and its count.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Histogram {
    pub buckets: Vec<(f64, u64)>,
    pub sum: f64,
    pub count: u64,
}

/// The node's metrics, the process's CPU time and the bytes it has written to storage, the host's waits and the
/// time they were read at.
#[derive(Clone, Debug)]
pub(super) struct Snapshot {
    at: Instant,
    histograms: BTreeMap<String, Histogram>,
    counters: BTreeMap<String, f64>,
    cpu_s: f64,
    written_bytes: Option<u64>,
    waits: Waits,
}

/// What the node did between two snapshots.
#[derive(Clone, Debug)]
pub(super) struct Delta {
    pub secs: f64,
    pub price_to_stamp: Histogram,
    pub request: Histogram,
    /// The node's own time for each market order that filled (`metrics::latency::TimedMarketOrder`).
    pub market_order: Histogram,
    /// The time of those orders in each stage, in the order of `STAGES`.
    pub stages: Vec<Histogram>,
    /// The time of those orders outside the stages that a slow disk lengthens.
    pub own: Histogram,
    pub stream_lag: Histogram,
    pub batch: Histogram,
    pub busy_share: f64,
    pub cpu_cores: f64,
    pub commands: f64,
    /// The bytes the process wrote to storage, its log, history and caches included; None where the host does not
    /// count them.
    pub written_bytes: Option<u64>,
    pub host: Waited,
}

/// A budget a leg broke: what, at which quantile, the figure and the bar.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Breach {
    pub budget: &'static str,
    pub quantile: &'static str,
    pub figure: f64,
    pub bar: f64,
}

impl Histogram {
    /// The observations between `earlier` and this.
    fn since(&self, earlier: &Histogram) -> Histogram {
        let buckets = self
            .buckets
            .iter()
            .map(|(bound, count)| {
                let before = earlier.buckets.iter().find(|(b, _)| b == bound).map_or(0, |(_, c)| *c);
                (*bound, count.saturating_sub(before))
            })
            .collect();
        Histogram { buckets, sum: self.sum - earlier.sum, count: self.count.saturating_sub(earlier.count) }
    }

    /// The `q` quantile, interpolated within its bucket as Prometheus's `histogram_quantile` does,
    /// in seconds; the highest finite bound for one past it, and 0 with no observations.
    pub(super) fn quantile(&self, q: f64) -> f64 {
        let wanted = q * self.count as f64;
        let mut below = (0.0, 0u64);
        for (bound, count) in &self.buckets {
            if *count as f64 >= wanted && wanted > 0.0 {
                if bound.is_infinite() {
                    return below.0;
                }
                let within = (count - below.1) as f64;
                let share = if within == 0.0 { 1.0 } else { (wanted - below.1 as f64) / within };
                return below.0 + (bound - below.0) * share;
            }
            below = (*bound, *count);
        }
        0.0
    }

    /// Whether at least the `q` share of observations are within `bound`, one of the buckets'
    /// bounds: exactly whether the `q` quantile is within it.
    pub(super) fn within(&self, q: f64, bound: f64) -> bool {
        let at = self.buckets.iter().find(|(b, _)| (b - bound).abs() < bound * 1e-9).map(|(_, count)| *count);
        let at = at.unwrap_or_else(|| panic!("{bound} is no bucket bound"));
        at as f64 >= (q * self.count as f64).ceil()
    }

    /// Whether at least the `q` share of observations are within the highest bucket bound at or below `bound`, so the
    /// `q` quantile is surely within `bound` with no interpolation in a bucket deciding it; never with no observations.
    pub(super) fn surely_within(&self, q: f64, bound: f64) -> bool {
        let at = self.buckets.iter().take_while(|(b, _)| *b <= bound).last().map_or(0, |(_, count)| *count);
        self.count > 0 && at as f64 >= (q * self.count as f64).ceil()
    }
}

impl Snapshot {
    /// The node's metrics now, from their text, the process's CPU time and bytes written, and the host's waits.
    pub(super) fn take(metrics: &Metrics) -> Self {
        let (histograms, counters) = parse(&metrics.encode());
        let written_bytes = std::fs::read_to_string("/proc/self/io").ok().as_deref().and_then(write_bytes);
        Snapshot { at: Instant::now(), histograms, counters, cpu_s: process().0, written_bytes, waits: Waits::now() }
    }

    /// What the node did from `earlier` to this.
    pub(super) fn since(&self, earlier: &Snapshot) -> Delta {
        let secs = self.at.duration_since(earlier.at).as_secs_f64().max(1e-9);
        let histogram = |name: &str| {
            let (now, then) = (self.histograms.get(name).cloned().unwrap_or_default(), earlier.histograms.get(name));
            now.since(then.unwrap_or(&Histogram::default()))
        };
        let counter = |name: &str| {
            self.counters.get(name).copied().unwrap_or(0.0) - earlier.counters.get(name).copied().unwrap_or(0.0)
        };
        Delta {
            secs,
            price_to_stamp: histogram(PRICE_TO_STAMP),
            request: histogram(REQUEST),
            market_order: histogram(MARKET_ORDER),
            stages: STAGES
                .iter()
                .map(|stage| histogram(&format!("engine_api_market_order_{}_seconds", stage.name)))
                .collect(),
            own: histogram(OWN),
            stream_lag: histogram(STREAM_LAG),
            batch: histogram(BATCH),
            busy_share: counter(BUSY) / secs,
            cpu_cores: (self.cpu_s - earlier.cpu_s) / secs,
            commands: counter(COMMANDS),
            written_bytes: self.written_bytes.zip(earlier.written_bytes).map(|(now, then)| now.saturating_sub(then)),
            host: self.waits.since(&earlier.waits),
        }
    }
}

/// Every histogram and every counter in `text`, the registry's encoding, each counter summed over
/// its labels. A histogram is a family its `# TYPE` line names one, whose sum and count come before
/// its buckets.
fn parse(text: &str) -> (BTreeMap<String, Histogram>, BTreeMap<String, f64>) {
    let (mut histograms, mut counters) = (BTreeMap::<String, Histogram>::new(), BTreeMap::new());
    for line in text.lines() {
        if let Some(family) = line.strip_prefix("# TYPE ").and_then(|rest| rest.strip_suffix(" histogram")) {
            histograms.insert(family.to_owned(), Histogram::default());
            continue;
        }
        let Some((series, value)) = line.rsplit_once(' ').filter(|_| !line.starts_with('#')) else { continue };
        let Ok(value) = value.parse::<f64>() else { continue };
        let (name, labels) = series.split_once('{').unwrap_or((series, ""));
        let part = |suffix: &str| name.strip_suffix(suffix).filter(|family| histograms.contains_key(*family));
        if let Some(family) = part("_bucket") {
            let bound = labels.split("le=\"").nth(1).and_then(|rest| rest.split('"').next());
            let bound = match bound {
                Some("+Inf") => f64::INFINITY,
                Some(bound) => bound.parse().unwrap_or(f64::NAN),
                None => continue,
            };
            histograms.get_mut(family).expect("a histogram").buckets.push((bound, value as u64));
        } else if let Some(family) = part("_sum") {
            histograms.get_mut(family).expect("a histogram").sum = value;
        } else if let Some(family) = part("_count") {
            histograms.get_mut(family).expect("a histogram").count = value as u64;
        } else if name.ends_with("_total") {
            *counters.entry(name.to_owned()).or_default() += value;
        }
    }
    (histograms, counters)
}

/// The process's CPU time in seconds and its resident memory in MiB, as `ps` reports them.
pub(super) fn process() -> (f64, u64) {
    let out = std::process::Command::new("ps")
        .args(["-o", "time=,rss=", "-p", &std::process::id().to_string()])
        .output()
        .expect("ps runs");
    let text = String::from_utf8_lossy(&out.stdout);
    let mut fields = text.split_whitespace();
    let cpu = fields.next().map_or(0.0, cpu_seconds);
    let rss_kib: u64 = fields.next().and_then(|rss| rss.parse().ok()).unwrap_or(0);
    (cpu, rss_kib >> 10)
}

/// The `write_bytes` of a `/proc/self/io`: the bytes the process has caused to be written to storage.
fn write_bytes(io: &str) -> Option<u64> {
    io.lines().find_map(|line| line.strip_prefix("write_bytes:")).and_then(|bytes| bytes.trim().parse().ok())
}

/// What a window prints beside its breaches: the batch time, which the log's sync and the release
/// behind it make up, at p50, p99 and p999, the API's request time at p50, the sequencer's busy share and the
/// host's waits. A sync held for `t` holds every batch formed meanwhile, their times spread from `t` down to
/// nothing, so in a window of `w` seconds, at any batch rate, it reaches p999 as about `t - w / 1000` (24 ms short in
/// a 24 s window), and p99, about `t - w / 100`, only past 240 ms: p999 names one stall that breaks a tail bar, and
/// p99 many. The medians say whether the log's syncs or the API held a window's median order. The busy share is the
/// window's mean, which a hold of under a second barely moves.
pub(super) fn window_figures(node: &Delta) -> String {
    let at = |q: f64| node.batch.quantile(q) * 1e6;
    let (p50, p99, p999, request) = (at(0.5), at(0.99), at(0.999), node.request.quantile(0.5) * 1e6);
    format!(
        "batch_p50_us={p50:.0} batch_p99_us={p99:.0} batch_p999_us={p999:.0} request_p50_us={request:.0} \
         busy_share={:.3} {}",
        node.busy_share, node.host
    )
}

/// Formats the median and p99 of a window's market orders in each stage, in microseconds. A `*` marks a stage that a
/// slow disk lengthens. The `own` figures are the time outside those stages, which a slow pace holds to the bar before
/// it excuses the client's median (`storage::Slow::own_within`).
pub(super) fn stage_figures(node: &Delta) -> String {
    let at = |histogram: &Histogram, q: f64| (histogram.quantile(q) * 1e6).round() as u64;
    let each: Vec<String> = STAGES
        .iter()
        .zip(&node.stages)
        .map(|(stage, histogram)| {
            let mark = if stage.disk { "*" } else { "" };
            format!("{}{mark}={}/{}", stage.name, at(histogram, 0.5), at(histogram, 0.99))
        })
        .collect();
    format!("[p50/p99_us {} own={}/{}]", each.join(" "), at(&node.own, 0.5), at(&node.own, 0.99))
}

/// The client's order median in a window, excused or not: the median and its bar, the generator's median lateness in
/// handing the orders out and median time from handing one out to writing it, the most a slow pace excuses the median
/// to by the generator's lateness (`storage::Slow::bound_us`), the node's own median for its market orders that filled
/// and how many it timed, the client's median less the node's, which is the time outside the node, and the most the
/// node's median may stand at for a slow pace to excuse the client's (`storage::Slow::node_bound_us`). Then the node's
/// own p99 and p999, which a slow pace holds to each tail's bar and the log's longest hold through the storage's stalls
/// when it excuses an order tail.
pub(super) fn order_figures(figures: &Figures, node: &Delta, slow: &Slow) -> String {
    let (p50, bar) = (figures.order_to_fill_us.p50, order_to_fill_bars()[0]);
    let node_us = |q: f64| node.market_order.quantile(q) * 1e6;
    let node_p50 = node_us(0.5);
    format!(
        "[p50_us={p50} bar_us={bar} lateness_p50_us={} to_write_p50_us={} slow_bound_us={:.0} \
         node_p50_us={node_p50:.0} node_orders={} client_minus_node_us={:.0} node_bound_us={:.0} node_p99_us={:.0} \
         node_p999_us={:.0}]",
        figures.order_lateness_us.p50,
        figures.order_to_write_us.p50,
        slow.bound_us(bar as f64),
        node.market_order.count,
        p50 as f64 - node_p50,
        slow.node_bound_us(bar as f64),
        node_us(0.99),
        node_us(0.999)
    )
}

/// `[[dd-]hh:]mm:ss[.ss]` as seconds.
fn cpu_seconds(time: &str) -> f64 {
    let (days, clock) = time.split_once('-').map_or((0.0, time), |(days, clock)| (days.parse().unwrap_or(0.0), clock));
    let clock = clock.split(':').fold(0.0, |total, part| total * 60.0 + part.parse::<f64>().unwrap_or(0.0));
    days * 86_400.0 + clock
}

/// The process's highest resident memory in MiB since `reset`, sampled every second.
pub(super) struct Resident {
    peak: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
}

impl Resident {
    /// Starts sampling.
    pub(super) fn start() -> Self {
        let (peak, stop) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
        let (into, stopped) = (peak.clone(), stop.clone());
        std::thread::spawn(move || {
            while !stopped.load(Ordering::Relaxed) {
                into.fetch_max(process().1, Ordering::Relaxed);
                std::thread::sleep(Duration::from_secs(1));
            }
        });
        Resident { peak, stop }
    }

    /// The highest sampled since the last reset; the next second's sample starts the next peak.
    pub(super) fn reset(&self) -> u64 {
        self.peak.swap(0, Ordering::Relaxed)
    }
}

impl Drop for Resident {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// The order-to-fill bars at this runner's scale (`rerun::scaled`: 1 unless CI sets it, never below
/// #904's).
pub(super) fn order_to_fill_bars() -> [u64; 3] {
    ORDER_TO_FILL_US.map(|bar| scaled(bar.into()) as u64)
}

/// The stream lag's p99 bar in milliseconds at this runner's scale.
fn stream_lag_bar_ms() -> u64 {
    scaled(STREAM_LAG_P99_MS.into()) as u64
}

/// The budgets `figures` and `node` break, of #904's launch bar.
pub(super) fn judge(figures: &Figures, node: &Delta) -> Vec<Breach> {
    let mut breaches = Vec::new();
    let quantiles = ["p50", "p99", "p999"];
    let fill = &figures.order_to_fill_us;
    let fills = [fill.p50, fill.p99, fill.p999];
    for ((quantile, figure), bar) in quantiles.iter().zip(fills).zip(order_to_fill_bars()) {
        if figure > bar {
            breaches.push(Breach { budget: "order_to_fill_us", quantile, figure: figure as f64, bar: bar as f64 });
        }
    }
    for ((quantile, q), bar) in quantiles.iter().zip([0.5, 0.99, 0.999]).zip(PRICE_TO_STAMP_S) {
        if !node.price_to_stamp.within(q, bar) {
            let figure = node.price_to_stamp.quantile(q) * 1e6;
            breaches.push(Breach { budget: "price_to_stamp_us", quantile, figure, bar: bar * 1e6 });
        }
    }
    // The bar holds every subscriber: a frame reaches each within it, at its own p99.
    if figures.slowest_subscriber_p99_ms > stream_lag_bar_ms() {
        let (figure, bar) = (figures.slowest_subscriber_p99_ms as f64, stream_lag_bar_ms() as f64);
        breaches.push(Breach { budget: "stream_lag_ms", quantile: "p99", figure, bar });
    }
    if node.busy_share > BUSY_SHARE {
        breaches.push(Breach {
            budget: "sequencer_busy_share",
            quantile: "mean",
            figure: node.busy_share,
            bar: BUSY_SHARE,
        });
    }
    breaches
}

/// The share of a leg's requests, a thousandth rounded up, that may be answered 429 with the leg still
/// measuring what it claims. The traders send under their tier's request rate, but the node's screening
/// slots, which its background refreshes of kept decisions share with an account's and a client's own
/// requests, can all be held by a trader's requests bunched behind a stall of the client's connection,
/// and the node answers the next 429, or a `screening_capacity` rejection, by design. A leg refused more often than this, or refused any
/// other way, did not measure what it claims.
const LIMITED_PER_THOUSAND: u64 = 1;

/// Whether a reply's name, a request kind and its outcome (`generator::traders`), is the node's answer that no
/// screening slot was free: a 429, or a 200 carrying a `screening_capacity` rejection. Both come of the slots being
/// held, as a stall of the runner holds them, and the node answers them by design.
fn is_limited(reply: &str) -> bool {
    reply.ends_with("_429") || reply.ends_with("_rejected_screening_capacity")
}

/// What keeps a leg from measuring what it claims, which no budget can show: a request refused (over
/// `LIMITED_PER_THOUSAND` a thousand answered 429 or rejected for want of a screening slot, any other), rejected or
/// unanswered, no market order filled, a subscriber that took no frame, lost its
/// connection or had not taken the leg's last commands by the end of its drain, or no price
/// stamped.
pub(super) fn unmeasured(figures: &Figures, node: &Delta) -> Vec<String> {
    let requests: u64 = figures.sent.values().sum();
    let limited: u64 = figures.replies.iter().filter(|(reply, _)| is_limited(reply)).map(|(_, count)| count).sum();
    let refused = figures.refused.saturating_sub(limited);
    let gaps = [
        (refused > 0, format!("{refused} requests refused, rejected or failed")),
        (
            limited > (requests * LIMITED_PER_THOUSAND).div_ceil(1_000),
            format!(
                "{limited} of {requests} requests answered 429 or rejected for want of a screening slot, over \
                 {LIMITED_PER_THOUSAND} in a thousand"
            ),
        ),
        (figures.unanswered > 0, format!("{} requests unanswered at the drain's end", figures.unanswered)),
        (figures.order_to_fill_us.count == 0, "no market order filled".to_owned()),
        (figures.silent_subscribers > 0, format!("{} subscribers took no frame", figures.silent_subscribers)),
        (figures.disconnects > 0, format!("{} subscriber connections ended", figures.disconnects)),
        (
            figures.behind_subscribers > 0,
            format!(
                "{} subscribers had not taken the leg's last commands by its drain's end",
                figures.behind_subscribers
            ),
        ),
        (node.price_to_stamp.count == 0, "no price stamped".to_owned()),
    ];
    gaps.into_iter().filter(|(gap, _)| *gap).map(|(_, why)| why).collect()
}

/// A loaded runner's tolerance, as `sequencer::wait_bench::price_wait_budget` grants one: a budget at
/// the median must hold in every window, and one at a tail, or the busy share, in all but `misses`
/// of them. Returns what failed it.
pub(super) fn tolerate(windows: &[Vec<Breach>], misses: usize) -> Vec<String> {
    let mut failed = Vec::new();
    let mut tails: BTreeMap<(&'static str, &'static str), usize> = BTreeMap::new();
    for (index, breaches) in windows.iter().enumerate() {
        for breach in breaches {
            if breach.quantile == "p50" {
                failed
                    .push(format!("window {index}: {} p50 {:.0} over {:.0}", breach.budget, breach.figure, breach.bar));
            } else {
                *tails.entry((breach.budget, breach.quantile)).or_default() += 1;
            }
        }
    }
    for ((budget, quantile), count) in tails {
        if count > misses {
            failed.push(format!("{budget} {quantile} over its bar in {count} of {} windows", windows.len()));
        }
    }
    failed
}

/// Prints a leg's figures, and the budgets it broke.
pub(super) fn print(leg: &str, multiple: f64, figures: &Figures, node: &Delta, rss_mib: u64, breaches: &[Breach]) {
    let us = |q: &Quantiles| format!("p50={} p99={} p999={} max={} count={}", q.p50, q.p99, q.p999, q.max, q.count);
    let node_us = |h: &Histogram| {
        let at = |q| (h.quantile(q) * 1e6).round() as u64;
        format!("p50={} p99={} p999={} count={}", at(0.5), at(0.99), at(0.999), h.count)
    };
    let replies: Vec<String> = figures.replies.iter().map(|(kind, count)| format!("{kind}={count}")).collect();
    println!(
        "LOAD leg={leg} multiple={multiple} secs={:.0} requests={} fills={} late={} refused={} unanswered={} \
         commands_per_second={:.0} replies[{}]",
        node.secs,
        figures.sent.values().sum::<u64>(),
        figures.fills,
        figures.late,
        figures.refused,
        figures.unanswered,
        node.commands / node.secs,
        replies.join(" ")
    );
    println!(
        "LOAD leg={leg} order_to_fill_us {} bar={ORDER_TO_FILL_US:?} scale={} scaled_bar={:?}",
        us(&figures.order_to_fill_us),
        scale(),
        order_to_fill_bars()
    );
    println!("LOAD leg={leg} cold_order_to_fill_us {}", us(&figures.cold_order_to_fill_us));
    println!("LOAD leg={leg} lapsing_order_to_fill_us {}", us(&figures.lapsing_order_to_fill_us));
    println!("LOAD leg={leg} queued_order_to_fill_us {}", us(&figures.queued_order_to_fill_us));
    println!("LOAD leg={leg} request_us(client) {}", us(&figures.request_us));
    println!("LOAD leg={leg} api_request_us(node) {}", node_us(&node.request));
    println!("LOAD leg={leg} api_market_order_us(node) {}", node_us(&node.market_order));
    println!("LOAD leg={leg} api_market_order_stages(node) {}", stage_figures(node));
    let bar: Vec<u64> = PRICE_TO_STAMP_S.iter().map(|s| (s * 1e6) as u64).collect();
    println!("LOAD leg={leg} price_to_stamp_us {} bar={bar:?}", node_us(&node.price_to_stamp));
    println!(
        "LOAD leg={leg} stream_lag_ms(client) {} slowest_subscriber_p99={} silent={} frames={} quote_frames={} \
         disconnects={} bar_p99={STREAM_LAG_P99_MS} scale={} scaled_bar_p99={}",
        us(&figures.stream_lag_ms),
        figures.slowest_subscriber_p99_ms,
        figures.silent_subscribers,
        figures.frames,
        figures.quote_frames,
        figures.disconnects,
        scale(),
        stream_lag_bar_ms()
    );
    println!("LOAD leg={leg} stream_send_us(node) {}", node_us(&node.stream_lag));
    println!("LOAD leg={leg} sequencer_batch_us {}", node_us(&node.batch));
    println!(
        "LOAD leg={leg} sequencer_busy_share={:.3} bar={BUSY_SHARE} process_cpu_cores={:.2} \
         process_resident_mib={rss_mib} {}",
        node.busy_share, node.cpu_cores, node.host
    );
    let verdict = if breaches.is_empty() { "within".to_owned() } else { format!("OVER {breaches:?}") };
    println!("LOAD bar leg={leg} multiple={multiple} {verdict}");
}

#[cfg(test)]
mod tests;
