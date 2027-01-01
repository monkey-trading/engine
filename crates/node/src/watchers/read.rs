//! This module reads the listed watchers. Each watcher is read on a loop of its own every `READ_EVERY`, which is a
//! third of the interval that the watcher signs at. A new status is therefore read within a third of the interval, and
//! a slow watcher holds back no other. Every `EVALUATE_EVERY` the node works out each watcher's state from what it has
//! read. A watcher whose newest status grows too old therefore turns silent on the gauge and the alert within that
//! time, whatever its reads do.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use reqwest::StatusCode;
use reqwest::header::HeaderMap;

use engine_wire::watcher::{
    Health, ListedWatcher, STATUS_INTERVAL_MS, STATUS_PATH, STATUS_SIGNATURE_HEADER, STATUS_SIGNATURE_PQ_HEADER,
    WatcherStatus, verify_status,
};
use tokio::task::JoinSet;
use tokio::time::MissedTickBehavior;
use tracing::{info, warn};

use crate::watchers::alert::Below;
use crate::watchers::{Failure, Feed, WatchersView, Writer, count, state};

use crate::metrics::Metrics;

/// How often each watcher is read, which is a third of the interval that the watcher signs at.
const READ_EVERY: Duration = Duration::from_millis(STATUS_INTERVAL_MS / 3);

/// How long a read of one watcher may take, including its body.
const READ_DEADLINE: Duration = Duration::from_secs(10);

/// How often the node works out the gauge and the alert from the reads.
const EVALUATE_EVERY: Duration = Duration::from_secs(1);

/// The most bytes of a status that the node reads. A status is a few kilobytes, most of them the ML-DSA-65 public key.
const MAX_STATUS_BYTES: usize = 64 * 1024;

/// Starts the reads of `feed`'s watchers in `tasks`, each recorded through its writer in `writers`, and returns the
/// feed. Returns none when the config lists no watcher. A production build then raises `watchers_below_two`, and the
/// episode ends when the turn's tasks stop. Every episode of the alert ends that way.
/// Error cases:
/// - a watcher's HTTP client cannot be built
pub(crate) fn spawn(
    (feed, writers): (Feed, Vec<Writer>),
    metrics: Arc<Metrics>,
    tasks: &mut JoinSet<(&'static str, anyhow::Result<()>)>,
) -> anyhow::Result<Option<Feed>> {
    spawn_every((feed, writers), metrics, tasks, (READ_EVERY, EVALUATE_EVERY), cfg!(feature = "production"))
}

/// Starts the reads as `spawn` does, reading each watcher every `every.0` and working out the states every `every.1`.
/// An empty list raises `watchers_below_two` only when `production` is set. A test shortens both times and sets
/// `production` either way.
/// Error cases:
/// - a watcher's HTTP client cannot be built
pub(crate) fn spawn_every(
    (feed, writers): (Feed, Vec<Writer>),
    metrics: Arc<Metrics>,
    tasks: &mut JoinSet<(&'static str, anyhow::Result<()>)>,
    every: (Duration, Duration),
    production: bool,
) -> anyhow::Result<Option<Feed>> {
    let listed = feed.listed();
    if listed.is_empty() {
        // No watcher is known to be healthy, so a production node raises the alert. A task of the turn holds the
        // episode, so that the episode ends when the turn's tasks stop.
        if production {
            let mut stopping = Stopping { metrics, below: Below::default() };
            stopping.below.raise_empty();
            tasks.spawn(async move {
                let _stopping = stopping;
                std::future::pending::<(&'static str, anyhow::Result<()>)>().await
            });
        }
        return Ok(None);
    }
    let readers = listed
        .into_iter()
        .zip(writers)
        .map(|((section, listed), writer)| {
            let status = reqwest::Url::parse(&section.url)
                .and_then(|origin| origin.join(STATUS_PATH))
                .with_context(|| format!("watchers.url {:?}", section.url))?;
            if section.danger_accept_invalid_certs {
                warn!(url = %section.url, "watchers.danger_accept_invalid_certs: the watcher's TLS certificate is not verified");
            }
            let client = crate::standby::peer_client(section.danger_accept_invalid_certs, READ_DEADLINE)?;
            Ok(Reader { status, listed, client, writer })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    info!(watchers = readers.len(), every = ?every.0, "reading the listed watchers' status");
    let served = feed.clone();
    tasks.spawn(async move { ("watchers", run(feed, readers, metrics, every).await) });
    Ok(Some(served))
}

/// Reads each watcher every `every.0`. Once each has been read, it counts the watchers in each state every `every.1`,
/// logs each watcher whose state changed, and keeps `watchers_below_two` up to date. It never ends of itself, since the
/// supervisor stops the node when any task ends.
/// Error cases:
/// - a watcher's reads end, which only a panic does
async fn run(
    feed: Feed,
    readers: Vec<Reader>,
    metrics: Arc<Metrics>,
    every: (Duration, Duration),
) -> anyhow::Result<()> {
    let mut reads = JoinSet::new();
    for reader in readers {
        let feed = feed.clone();
        reads.spawn(async move { reader.follow(&feed, every.0).await });
    }
    let mut stopping = Stopping { metrics: metrics.clone(), below: Below::default() };
    let mut states = Vec::new();
    let mut ticks = tokio::time::interval(every.1);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = ticks.tick() => {
                // Until each watcher has been read once, every state is a guess, which pages nothing.
                if feed.read_each() {
                    let view = feed.view();
                    count(&metrics.watchers, &view);
                    log_changes(&mut states, &view);
                    stopping.below.observe(&view);
                }
            }
            ended = reads.join_next() => anyhow::bail!("a watcher's reads ended: {ended:?}"),
        }
    }
}

/// What the turn's watcher tasks leave behind when they stop, as when a member's turn ends and its tasks are dropped.
/// The gauge is cleared, so that a member that follows its successor exports no watcher states that it no longer reads.
/// The `watchers_below_two` episode that the tasks raised ends.
struct Stopping {
    metrics: Arc<Metrics>,
    below: Below,
}

impl Drop for Stopping {
    fn drop(&mut self) {
        self.metrics.watchers.clear();
        self.below.stop();
    }
}

/// Logs each watcher whose state in `view` differs from its state in `states`, with its reasons. The function then
/// stores the new states in `states`. The first call logs every watcher's state.
pub(super) fn log_changes(states: &mut Vec<&'static str>, view: &WatchersView) {
    states.resize(view.watchers.len(), "");
    for (held, watcher) in states.iter_mut().zip(&view.watchers) {
        let now = state(&watcher.health);
        if *held != now {
            let reasons = match &watcher.health {
                Health::Healthy => String::new(),
                Health::Behind { reasons } => reasons.join("; "),
                Health::Silent { reason } | Health::Unverified { reason } => reason.clone(),
            };
            info!(url = %watcher.url, from = *held, to = now, "a listed watcher's state changed: {reasons}");
            *held = now;
        }
    }
}

/// One watcher's reader.
struct Reader {
    /// The watcher's status route, `<url>/v1/status`.
    status: reqwest::Url,
    listed: ListedWatcher,
    client: reqwest::Client,
    writer: Writer,
}

impl Reader {
    /// Reads the watcher every `every` and records each read at the time `feed`'s clock gives.
    async fn follow(&self, feed: &Feed, every: Duration) -> ! {
        let mut ticks = tokio::time::interval(every);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            let read = self.read().await;
            self.writer.record(read, feed.now_ms());
        }
    }

    /// Returns the watcher's status, if the watcher answers one that passes its check under the listed pair.
    async fn read(&self) -> Result<WatcherStatus, Failure> {
        let response = self.client.get(self.status.clone()).send().await.map_err(|e| {
            // A watcher's URL is public, so the error may name it.
            Failure::Unanswered(format!("the read failed: {:#}", anyhow::Error::new(e)))
        })?;
        let (ecdsa, pq) = signatures(response.status(), response.headers())?;
        let body = crate::standby::read_bounded(response, MAX_STATUS_BYTES, "the watcher's status")
            .await
            .map_err(|e| Failure::Unanswered(format!("{e:#}")))?;
        verify_status(&body, &ecdsa, &pq, &self.listed).map_err(|e| Failure::Unverified(e.to_string()))
    }
}

/// Returns the ECDSA and ML-DSA-65 signatures of an answer with status `code` and `headers`. An answer with an error
/// status is no answer. An answer without either signature header fails its checks.
pub(super) fn signatures(code: StatusCode, headers: &HeaderMap) -> Result<(String, String), Failure> {
    if !code.is_success() {
        return Err(Failure::Unanswered(format!("it answered {code}")));
    }
    let header = |name: &str| {
        let value = headers.get(name).and_then(|value| value.to_str().ok()).map(str::to_owned);
        value.ok_or_else(|| Failure::Unverified(format!("its answer has no {name} header")))
    };
    Ok((header(STATUS_SIGNATURE_HEADER)?, header(STATUS_SIGNATURE_PQ_HEADER)?))
}
