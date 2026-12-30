//! This module tracks the deployment's watchers for the trading server. The node reads the status of each watcher that
//! `[[watchers]]` lists, at `<url>/v1/status`, three times an interval (`read`). It checks each status against the
//! listed pair and the node's deployment (`engine_wire::watcher::verify_status`), and stores the newest status that
//! passes. `GET /v1/watchers` serves each watcher's state, which the node works out when the route is read
//! (`Feed::view`). Once each watcher has been read, the node also works out the states every second. The gauge
//! `engine_watchers{state}` then counts the watchers in each state, and Warning `watchers_below_two` stays raised while
//! fewer than two are healthy.
//!
//! What the node reports here is for operators and the dashboard. A page can also read each watcher itself and check
//! each status against the same listed pairs with the browser verifier (`engine-verify-wasm`'s
//! `verifyWatcherStatus`), so that what it shows of the watchers does not pass through the operator.

use std::sync::Arc;

use alloy::primitives::Address;
use engine_wire::watcher::{FRESH_WITHIN_MS, Health, ListedWatcher, STATUS_INTERVAL_MS, WatcherStatus, health};
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use serde::Serialize;
use tokio::sync::watch;

use crate::clock::Clock;
use crate::config::WatcherSection;
use crate::liveness::Released;
use crate::metrics::WatcherStateLabel;

mod alert;
mod read;
#[cfg(test)]
mod tests;

pub(crate) use read::spawn;
#[cfg(test)]
pub(crate) use read::spawn_every;

/// The result of the node's reads of one watcher.
#[derive(Clone, Debug, Default)]
struct Reading {
    /// The newest status that verified, and when the node read it, by its clock.
    verified: Option<(WatcherStatus, u64)>,
    /// Why the last read gave no status that verified, if it gave none. A read that the watcher did not answer leaves
    /// an earlier answer's `Failure::Unverified` in place.
    failed: Option<Failure>,
    /// Whether the node has read the watcher at all, answered or not.
    read: bool,
}

/// Why a read of a watcher gave no status that verified.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Failure {
    /// The watcher did not answer, or answered with an error status.
    Unanswered(String),
    /// The watcher's answer failed its checks. It carried no signatures, or a status that `verify_status` rejects.
    Unverified(String),
}

/// One listed watcher and what the node last read from it.
#[derive(Clone, Debug)]
struct Entry {
    section: WatcherSection,
    /// The newest result of the watcher's reads, which only the watcher's reader writes.
    reading: watch::Receiver<Reading>,
}

/// The watchers' readings, which the API and the evaluation task read. Each watcher's reader sends its readings on a
/// `watch` channel of its own (`Writer`).
#[derive(Clone)]
pub(crate) struct Feed {
    entries: Arc<[Entry]>,
    /// The deployment that this node serves, as its chain and vault, which each status must name.
    deployment: (u64, [u8; 20]),
    clock: Arc<dyn Clock>,
    /// The sequencer's newest released head. A watcher's copy is compared with the timestamp of the head's last durable
    /// command. With no `[log_heads]` there is no head, and the node's clock stands in.
    head: Option<watch::Receiver<Released>>,
}

/// The end of one watcher's channel that its reader writes.
pub(crate) struct Writer(watch::Sender<Reading>);

/// The answer to `GET /v1/watchers`, which gives every listed watcher's state at `read_at_ms`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct WatchersView {
    /// When the node worked out the states, in milliseconds since the Unix epoch.
    pub read_at_ms: u64,
    /// The timestamp that each watcher's copy is compared with, in milliseconds. It is the timestamp of the last
    /// durable command in the log. When the node knows no released head, it is the node's own clock.
    pub head_stamp_ms: u64,
    /// How often each watcher signs a status, in milliseconds.
    pub interval_ms: u64,
    /// How many listed watchers are healthy.
    pub healthy: usize,
    pub watchers: Vec<WatcherView>,
}

/// One watcher's state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct WatcherView {
    pub url: String,
    pub address: Address,
    pub pq_key_id: alloy::primitives::B256,
    /// The watcher's state, `healthy`, `behind`, `silent` or `unverified`, with the reasons for any but `healthy`.
    #[serde(flatten)]
    pub health: Health,
    /// The newest status that verified, as the watcher signed it, if the node has read one.
    pub status: Option<WatcherStatus>,
    /// When the node read that status, by its clock.
    pub received_at_ms: Option<u64>,
}

impl Feed {
    /// Returns a feed of `watchers` for the deployment of chain and vault `deployment`, with none of them read yet, and
    /// a writer for each watcher, in the same order.
    pub(crate) fn new(
        watchers: &[WatcherSection],
        deployment: (u64, [u8; 20]),
        clock: Arc<dyn Clock>,
        head: Option<watch::Receiver<Released>>,
    ) -> (Self, Vec<Writer>) {
        let (entries, writers): (Vec<Entry>, Vec<Writer>) = watchers
            .iter()
            .map(|section| {
                let (sender, reading) = watch::channel(Reading::default());
                (Entry { section: section.clone(), reading }, Writer(sender))
            })
            .unzip();
        (Self { entries: entries.into(), deployment, clock, head }, writers)
    }

    /// Returns every watcher's state at the node's current time.
    pub(crate) fn view(&self) -> WatchersView {
        let now_ms = self.now_ms();
        let head = self.head.as_ref().map(|head| head.borrow().tip_stamp()).filter(|stamp| *stamp > 0);
        let head_stamp_ms = head.unwrap_or(now_ms);
        let watchers: Vec<WatcherView> = self
            .entries
            .iter()
            .map(|entry| {
                let reading = entry.reading.borrow();
                WatcherView {
                    url: entry.section.url.clone(),
                    address: entry.section.address,
                    pq_key_id: entry.section.pq_key_id,
                    health: classify(&reading, now_ms, head_stamp_ms),
                    status: reading.verified.as_ref().map(|(status, _)| status.clone()),
                    received_at_ms: reading.verified.as_ref().map(|(_, at)| *at),
                }
            })
            .collect();
        let healthy = watchers.iter().filter(|watcher| watcher.health == Health::Healthy).count();
        WatchersView { read_at_ms: now_ms, head_stamp_ms, interval_ms: STATUS_INTERVAL_MS, healthy, watchers }
    }

    /// Returns the node's time in milliseconds since the Unix epoch.
    fn now_ms(&self) -> u64 {
        u64::try_from(self.clock.now_ms()).unwrap_or(0)
    }

    /// Returns the listed watchers, each in the form that `verify_status` accepts.
    fn listed(&self) -> Vec<(WatcherSection, ListedWatcher)> {
        self.entries
            .iter()
            .map(|entry| {
                let listed = ListedWatcher {
                    address: entry.section.address.into(),
                    pq_key_id: entry.section.pq_key_id.into(),
                    chain_id: self.deployment.0,
                    vault: self.deployment.1,
                };
                (entry.section.clone(), listed)
            })
            .collect()
    }

    /// Returns whether each watcher has been read at least once.
    fn read_each(&self) -> bool {
        self.entries.iter().all(|entry| entry.reading.borrow().read)
    }
}

impl Writer {
    /// Records a read of the watcher at `at_ms` by the node's clock. The read gave a status that verified, or the
    /// reason why it gave none.
    ///
    /// A status signed before the one held is not stored, so an old status answered again does not hide a newer one. A
    /// held status signed more than `FRESH_WITHIN_MS` after `at_ms` is replaced all the same. Its watcher's clock was
    /// ahead, and the statuses that the watcher signs once its clock is right would otherwise all be older.
    fn record(&self, read: Result<WatcherStatus, Failure>, at_ms: u64) {
        self.0.send_modify(|reading| {
            reading.read = true;
            match read {
                Ok(status) => {
                    reading.failed = None;
                    let keep_held = reading.verified.as_ref().is_some_and(|(held, _)| {
                        held.signed_at_ms > status.signed_at_ms
                            && held.signed_at_ms <= at_ms.saturating_add(FRESH_WITHIN_MS)
                    });
                    if !keep_held {
                        reading.verified = Some((status, at_ms));
                    }
                }
                // A read that the watcher did not answer says nothing of its signatures. Only an answer that verifies
                // ends the state that an answer that failed its checks set.
                Err(Failure::Unanswered(_)) if matches!(reading.failed, Some(Failure::Unverified(_))) => {}
                Err(failure) => reading.failed = Some(failure),
            }
        });
    }
}

/// Returns the state of a watcher whose reads gave `reading`, at `now_ms`. Its copy is compared with `head_stamp_ms`.
/// - When the watcher's last answer failed its checks, the watcher is unverified, whatever it signed before.
/// - When a status passed its check, the state is the one that `engine_wire::watcher::health` gives. A silent state
///   also names the last read's failure.
/// - When no status has passed its check, the watcher is silent.
fn classify(reading: &Reading, now_ms: u64, head_stamp_ms: u64) -> Health {
    if let Some(Failure::Unverified(reason)) = &reading.failed {
        return Health::Unverified { reason: reason.clone() };
    }
    let unanswered = match &reading.failed {
        Some(Failure::Unanswered(reason)) => Some(reason.as_str()),
        _ => None,
    };
    match (&reading.verified, unanswered) {
        (Some((status, _)), unanswered) => match health(status, now_ms, head_stamp_ms) {
            Health::Silent { reason } => match unanswered {
                Some(why) => Health::Silent { reason: format!("{reason}, and the last read failed: {why}") },
                None => Health::Silent { reason },
            },
            other => other,
        },
        (None, Some(why)) => Health::Silent { reason: format!("no status has verified yet: {why}") },
        (None, None) => {
            Health::Silent { reason: format!("no status read yet; the node reads one within {FRESH_WITHIN_MS} ms") }
        }
    }
}

/// Returns the name of `health`'s state, as the gauge's label and the view's `state` give it.
fn state(health: &Health) -> &'static str {
    match health {
        Health::Healthy => "healthy",
        Health::Behind { .. } => "behind",
        Health::Silent { .. } => "silent",
        Health::Unverified { .. } => "unverified",
    }
}

/// Sets the gauge of each state to the watchers `view` puts in it.
fn count(gauge: &Family<WatcherStateLabel, Gauge>, view: &WatchersView) {
    for name in ["healthy", "behind", "silent", "unverified"] {
        let watchers = view.watchers.iter().filter(|watcher| state(&watcher.health) == name).count();
        gauge.get_or_create(&WatcherStateLabel { state: name }).set(i64::try_from(watchers).unwrap_or(i64::MAX));
    }
}
