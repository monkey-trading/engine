//! Times a market order that filled in the node, stage by stage, from the API admitting the request to the reply.
//!
//! The load scenario has to tell the time that a slow disk adds to an order from the time that the node's own work
//! takes. The stages in `STAGES` make that split. Two of them wait on the disk: the log's sync, and the wait for the log
//! to hold the commands that the trader's view read. The others are the node's own work, including waits on inline
//! syncs on the sequencer's thread. The module records the times. The excuse that reads them is in
//! `load_scenario::storage`.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use prometheus_client::metrics::histogram::Histogram;
use prometheus_client::registry::Registry;

use crate::metrics::latency::{LATENCY_BUCKETS, MARKET_ORDER_BUCKETS};

/// One stage of a market order.
#[derive(Clone, Copy, Debug)]
pub struct Stage {
    /// The stage's name in a metric and in the load scenario's figures.
    pub name: &'static str,
    /// Whether a slow disk lengthens the stage.
    pub disk: bool,
    /// What the stage times, for the metric's help text.
    what: &'static str,
}

/// The stages of a market order in the order it passes them, each with whether a slow disk lengthens it, its name in
/// a metric and what it times.
pub const STAGES: [Stage; 8] = [
    Stage { name: "admission", disk: false, what: "admitting the request and screening its account" },
    Stage { name: "queue", disk: false, what: "waiting for the sequencer to take the command off its queue" },
    Stage { name: "batch", disk: false, what: "the sequencer's batch, until its entries are handed to the log's sync" },
    Stage { name: "sync", disk: true, what: "the log's write and sync of the batch's entries" },
    Stage { name: "release", disk: false, what: "sending the reply once the entries are durable" },
    Stage { name: "deliver", disk: false, what: "the reply reaching the API's handler after the sequencer sent it" },
    Stage { name: "view", disk: false, what: "reading the trader's view of the fill" },
    Stage { name: "durable", disk: true, what: "waiting for the log to hold every command that view read" },
];

/// The bucket bounds of a stage's histogram, in seconds. They are the market order's, with the latency buckets below
/// them, because a stage can take far less than half a millisecond.
pub const STAGE_BUCKETS: [f64; 75] = {
    let mut bounds = [0.0; 75];
    let mut at = 0;
    let mut low = 0;
    while LATENCY_BUCKETS[low] < MARKET_ORDER_BUCKETS[0] {
        bounds[at] = LATENCY_BUCKETS[low];
        (at, low) = (at + 1, low + 1);
    }
    let mut order = 0;
    while order < MARKET_ORDER_BUCKETS.len() {
        bounds[at] = MARKET_ORDER_BUCKETS[order];
        (at, order) = (at + 1, order + 1);
    }
    bounds
};

/// Holds the instants the sequencer reaches with a market order's command. Each is set once. The instants are when the
/// sequencer takes the request off its queue, stages its batch for the sync, learns that the log holds the entries, and
/// sends the reply.
#[derive(Debug, Default)]
pub struct OrderTrace {
    picked: OnceLock<Instant>,
    staged: OnceLock<Instant>,
    synced: OnceLock<Instant>,
    replied: OnceLock<Instant>,
}

impl OrderTrace {
    /// Returns a trace with no instant set.
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    /// Records that the sequencer took the request off its queue at `at`.
    pub fn picked(&self, at: Instant) {
        let _ = self.picked.set(at);
    }

    /// Records that the request's batch was staged for the log's sync at `at`.
    pub fn staged(&self, at: Instant) {
        let _ = self.staged.set(at);
    }

    /// Records that the log held the request's entries durably at `at`.
    pub fn synced(&self, at: Instant) {
        let _ = self.synced.set(at);
    }

    /// Records that the sequencer sent the reply at `at`.
    pub fn replied(&self, at: Instant) {
        let _ = self.replied.set(at);
    }
}

/// Holds the instant the limits admitted a signed request. The handler of a market order times its stages from it.
#[derive(Clone, Copy, Debug)]
pub struct Arrival(pub Instant);

/// Holds what the API marks on a market order's reply to time its stages.
#[derive(Clone, Debug)]
pub struct OrderStages {
    /// When the limits admitted the request.
    pub admitted: Instant,
    /// When the API handed the command to the sequencer.
    pub submitted: Instant,
    /// The instants the sequencer reached.
    pub trace: Arc<OrderTrace>,
    /// When the reply reached the handler.
    pub received: Instant,
    /// When the trader's view had been read.
    pub viewed: Instant,
    /// When the log held every command that view read.
    pub durable: Instant,
}

/// Holds one order's time in each stage, in the order of `STAGES`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StageTimes(pub [Duration; 8]);

impl StageTimes {
    /// Returns the time in the stages that a slow disk lengthens. The wait for the log also includes the sequencer's
    /// delay in releasing a batch that is already durable. That delay is small beside a disk's wait.
    pub fn disk(&self) -> Duration {
        STAGES.iter().zip(self.0).filter(|(stage, _)| stage.disk).map(|(_, time)| time).sum()
    }
}

impl OrderStages {
    /// Returns each stage's time, or `None` while an instant of the sequencer's is unset or the instants are out of
    /// order, as for a request that the sequencer never sequenced.
    pub fn times(&self) -> Option<StageTimes> {
        let trace = &self.trace;
        let (picked, staged, synced, replied) =
            (*trace.picked.get()?, *trace.staged.get()?, *trace.synced.get()?, *trace.replied.get()?);
        let between = |from: Instant, to: Instant| to.checked_duration_since(from);
        Some(StageTimes([
            between(self.admitted, self.submitted)?,
            between(self.submitted, picked)?,
            between(picked, staged)?,
            between(staged, synced)?,
            between(synced, replied)?,
            between(replied, self.received)?,
            between(self.received, self.viewed)?,
            between(self.viewed, self.durable)?,
        ]))
    }
}

/// Holds the histograms that a market order's stages are timed into.
#[derive(Clone, Debug)]
pub struct StageHistograms {
    each: Vec<Histogram>,
    own: Histogram,
}

impl Default for StageHistograms {
    fn default() -> Self {
        let new = || Histogram::new(STAGE_BUCKETS);
        Self { each: STAGES.iter().map(|_| new()).collect(), own: new() }
    }
}

impl StageHistograms {
    /// Records the stages of a market order that filled, if its trace is whole. `took` is the order's whole time in the
    /// API. The order's own time is `took` less the disk's stages. It therefore includes encoding and signing the
    /// reply, which no stage covers.
    pub fn observe(&self, stages: &OrderStages, took: Duration) {
        let Some(times) = stages.times() else { return };
        for (histogram, time) in self.each.iter().zip(times.0) {
            histogram.observe(time.as_secs_f64());
        }
        let disk = times.disk();
        self.own.observe(took.saturating_sub(disk).as_secs_f64());
    }

    /// Returns how many orders each stage and the own time hold.
    #[cfg(test)]
    pub fn counts(&self) -> (Vec<u64>, u64) {
        let count = |histogram: &Histogram| crate::metrics::latency::observed(histogram).0;
        (self.each.iter().map(count).collect(), count(&self.own))
    }

    /// Registers each histogram under its `engine_` name.
    pub(super) fn register(&self, r: &mut Registry) {
        for (stage, histogram) in STAGES.iter().zip(&self.each) {
            r.register(
                format!("api_market_order_{}_seconds", stage.name),
                format!("Time that a market order that filled spent in this stage: {}", stage.what),
                histogram.clone(),
            );
        }
        r.register(
            "api_market_order_own_seconds",
            "Time that a market order that filled spent outside the log's sync and the wait for the log. It is the time \
             of the node's own work, and includes encoding and signing the reply",
            self.own.clone(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::latency::observed;

    /// Returns a whole order admitted at the current instant, with the milliseconds in each stage that `ms` gives, in
    /// the order of `STAGES`.
    fn order(ms: [u64; 8]) -> OrderStages {
        let base = Instant::now();
        let mut at = base;
        let mut next = |ms: u64| {
            at += Duration::from_millis(ms);
            at
        };
        let (submitted, picked, staged) = (next(ms[0]), next(ms[1]), next(ms[2]));
        let (synced, replied, received) = (next(ms[3]), next(ms[4]), next(ms[5]));
        let (viewed, durable) = (next(ms[6]), next(ms[7]));
        let trace = OrderTrace::new();
        trace.picked(picked);
        trace.staged(staged);
        trace.synced(synced);
        trace.replied(replied);
        OrderStages { admitted: base, submitted, trace, received, viewed, durable }
    }

    #[test]
    fn each_stage_is_the_time_between_its_two_instants() {
        let times = order([1, 2, 3, 40, 5, 6, 7, 80]).times().expect("every instant is set");
        assert_eq!(times.0, [1, 2, 3, 40, 5, 6, 7, 80].map(Duration::from_millis));
    }

    #[test]
    fn the_disk_stages_are_the_sync_and_the_wait_for_the_log() {
        let times = order([1, 2, 3, 40, 5, 6, 7, 80]).times().unwrap();
        assert_eq!(times.disk(), Duration::from_millis(120));
        let named: Vec<&str> = STAGES.iter().filter(|stage| stage.disk).map(|stage| stage.name).collect();
        assert_eq!(named, ["sync", "durable"]);
    }

    #[test]
    fn an_order_the_sequencer_never_released_is_not_timed() {
        let mut stages = order([1; 8]);
        stages.trace = OrderTrace::new();
        assert_eq!(stages.times(), None);
        let histograms = StageHistograms::default();
        histograms.observe(&stages, Duration::from_millis(8));
        assert_eq!(observed(&histograms.own).0, 0);
    }

    #[test]
    fn instants_out_of_order_are_not_timed() {
        let mut stages = order([1; 8]);
        stages.submitted = stages.admitted - Duration::from_millis(1);
        assert_eq!(stages.times(), None);
    }

    #[test]
    fn a_whole_order_is_observed_in_every_stage_and_its_own_time_is_its_reply_time_less_the_disk_stages() {
        let histograms = StageHistograms::default();
        // The stages take 144 ms, and the reply's encoding and signing take 6 ms more.
        histograms.observe(&order([1, 2, 3, 40, 5, 6, 7, 80]), Duration::from_millis(150));
        assert!(histograms.each.iter().all(|histogram| observed(histogram).0 == 1));
        assert_eq!(observed(&histograms.own).0, 1);
        assert!((observed(&histograms.own).1 - 0.030).abs() < 1e-9, "150 ms less the sync and the wait for the log");
        assert!((observed(&histograms.each[3]).1 - 0.040).abs() < 1e-9);
    }

    #[test]
    fn stage_buckets_reach_below_the_market_orders_and_keep_its_own() {
        assert_eq!(&STAGE_BUCKETS[..3], &[0.000_05, 0.000_1, 0.000_25]);
        assert_eq!(&STAGE_BUCKETS[3..], &MARKET_ORDER_BUCKETS);
        assert!(STAGE_BUCKETS.windows(2).all(|pair| pair[0] < pair[1]));
    }
}
