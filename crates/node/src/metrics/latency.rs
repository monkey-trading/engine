//! What a client waits for, on the monotonic clock: a venue quote from its receipt to its stamp, a
//! signed request from its admission to its reply, a market order's apart, and a command from its stamp
//! to its send to each stream subscriber; and how much of the time the sequencer's thread is busy. The
//! budgets the launch bar sets (1, 5, 10, 25, 50 and 100 ms) are bucket bounds, so the share of
//! observations within each is exact.

use std::sync::atomic::AtomicU64;
use std::time::Duration;

use axum::response::Response;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::histogram::Histogram;
use prometheus_client::registry::Registry;

use crate::metrics::stages::{OrderStages, StageHistograms};

/// The latency histograms' bucket bounds, in seconds: 50 µs to 5 s.
pub const LATENCY_BUCKETS: [f64; 16] =
    [0.000_05, 0.000_1, 0.000_25, 0.000_5, 0.001, 0.002_5, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0];

/// A market order's bucket bounds, in seconds: the launch bar's among them, half a millisecond apart from 5 ms to 20 ms,
/// a millisecond apart to 30 ms, and 50 ms apart from 100 ms to 1 s. A quantile read at a bound at or below a figure in
/// those ranges is then no more than that short of it, as the load scenario's excuses read the node's median and tails
/// (`load_scenario::storage`).
pub const MARKET_ORDER_BUCKETS: [f64; 72] = [
    0.000_5, 0.001, 0.001_5, 0.002, 0.002_5, 0.003, 0.004, 0.005, 0.005_5, 0.006, 0.006_5, 0.007, 0.007_5, 0.008,
    0.008_5, 0.009, 0.009_5, 0.01, 0.010_5, 0.011, 0.011_5, 0.012, 0.012_5, 0.013, 0.013_5, 0.014, 0.014_5, 0.015,
    0.015_5, 0.016, 0.016_5, 0.017, 0.017_5, 0.018, 0.018_5, 0.019, 0.019_5, 0.02, 0.021, 0.022, 0.023, 0.024, 0.025,
    0.026, 0.027, 0.028, 0.029, 0.03, 0.04, 0.05, 0.075, 0.1, 0.15, 0.2, 0.25, 0.3, 0.35, 0.4, 0.45, 0.5, 0.55, 0.6,
    0.65, 0.7, 0.75, 0.8, 0.85, 0.9, 0.95, 1.0, 2.5, 5.0,
];

/// The latencies a client sees, and the sequencer's busy time.
pub struct LatencyMetrics {
    pub price_to_stamp: Histogram,
    pub request: Histogram,
    pub market_order: Histogram,
    /// The stages of a market order that filled (`OrderStages`).
    pub stages: StageHistograms,
    pub stream_lag: Histogram,
    pub sequencer_busy: Counter<f64, AtomicU64>,
}

/// Marks the reply to a market order that filled, which `ReplyTimes` also times on its own: its screening, a call to
/// the source included, is part of its time.
#[derive(Clone, Copy, Debug)]
pub struct TimedMarketOrder;

/// Where a signed request's time from its admission to its reply goes: every request's, and a market order's its
/// reply marks (`TimedMarketOrder`).
#[derive(Clone, Debug)]
pub struct ReplyTimes {
    request: Histogram,
    market_order: Histogram,
    stages: StageHistograms,
}

impl Default for ReplyTimes {
    fn default() -> Self {
        Self {
            request: Histogram::new(LATENCY_BUCKETS),
            market_order: Histogram::new(MARKET_ORDER_BUCKETS),
            stages: StageHistograms::default(),
        }
    }
}

impl ReplyTimes {
    /// Records a request whose reply, `reply`, came `took` after its admission.
    pub fn observe(&self, reply: &Response, took: Duration) {
        self.request.observe(took.as_secs_f64());
        if reply.extensions().get::<TimedMarketOrder>().is_some() {
            self.market_order.observe(took.as_secs_f64());
            if let Some(stages) = reply.extensions().get::<OrderStages>() {
                self.stages.observe(stages, took);
            }
        }
    }
}

impl Default for LatencyMetrics {
    fn default() -> Self {
        Self {
            price_to_stamp: Histogram::new(LATENCY_BUCKETS),
            request: Histogram::new(LATENCY_BUCKETS),
            market_order: Histogram::new(MARKET_ORDER_BUCKETS),
            stages: StageHistograms::default(),
            stream_lag: Histogram::new(LATENCY_BUCKETS),
            sequencer_busy: Counter::default(),
        }
    }
}

impl LatencyMetrics {
    /// Adds `spent` to the sequencer's busy time.
    pub fn busy(&self, spent: Duration) {
        self.sequencer_busy.inc_by(spent.as_secs_f64());
    }

    /// The histograms a signed request's reply is timed into.
    pub fn reply_times(&self) -> ReplyTimes {
        ReplyTimes {
            request: self.request.clone(),
            market_order: self.market_order.clone(),
            stages: self.stages.clone(),
        }
    }

    /// Registers each metric under its `engine_` name.
    pub(super) fn register(&self, r: &mut Registry) {
        r.register(
            "price_to_stamp_seconds",
            "Time from a venue quote's receipt at its venue task to its stamp; a repeat of the mid the engine holds, \
             held back to refresh it, counts from when the venue task sends it",
            self.price_to_stamp.clone(),
        );
        r.register(
            "api_request_seconds",
            "Time from the API admitting a signed request (a POST or DELETE) past its client's rate to its reply",
            self.request.clone(),
        );
        r.register(
            "api_market_order_seconds",
            "Time from the API admitting a market order that filled to its reply, its screening included",
            self.market_order.clone(),
        );
        self.stages.register(r);
        r.register(
            "stream_lag_seconds",
            "Time from a command's stamp to its send to a stream subscriber, for each subscriber sent it live; a \
             message a subscriber that fell behind reads back from the log is not timed",
            self.stream_lag.clone(),
        );
        r.register(
            "sequencer_busy_seconds",
            "Time the sequencer's thread spends sequencing batches and releasing them, not waiting for a request; its \
             rate is the share of the time the thread is busy",
            self.sequencer_busy.clone(),
        );
    }
}

/// How many observations `histogram` holds and their sum, as its encoding gives them.
#[cfg(test)]
pub fn observed(histogram: &Histogram) -> (u64, f64) {
    let mut registry = Registry::default();
    registry.register("observed", "", histogram.clone());
    let mut text = String::new();
    prometheus_client::encoding::text::encode(&mut text, &registry).expect("a histogram encodes");
    let value = |name: &str| text.lines().find_map(|line| line.strip_prefix(name)).map(str::trim);
    let count = value("observed_count ").and_then(|count| count.parse().ok()).unwrap_or(0);
    (count, value("observed_sum ").and_then(|sum| sum.parse().ok()).unwrap_or(0.0))
}
