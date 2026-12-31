//! This module runs the marks task. The task keeps the derived cache current from the sequencer's live mark reports.
//! It also backfills provider history for listed markets that the feeds map to a provider.
//!
//! The sequencer hands samples to the task through a bounded queue and never waits for the task. A sample is dropped
//! when the queue is full.
//!
//! The task is supervised like every other task. An error stops the node, because the cache shares the history
//! directory's disk. Samples that a slow disk drops are re-derived at the next full recovery without `[snapshots]`.
//! Dropped samples never affect a root.
//!
//! This module does not store the buckets. `marks::store` writes them to the cache file.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context;
use engine_core::types::{MarketId, Millis};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, interval};
use tracing::{info, warn};

use crate::config::BackfillSection;
use crate::history::marks::backfill::{self, Keys, Listing, Providers, Source};
use crate::history::marks::fold::MarkFold;
use crate::history::marks::store::{Coverage, Store};
use crate::history::marks::{Freeze, MarkSample, Report};
use crate::sequencer::{Query, Request};

/// How many samples the task buffers before one write, 512. The one-second flush (`FLUSH_EVERY`) writes first unless
/// samples arrive faster than 512 a second. This limit therefore sets a write's size only in a burst. The task
/// receives no samples while it writes, and the channel holds `QUEUE` samples, 4,096. A write drops no sample unless
/// more arrive during it than the channel has free when it starts.
///
/// No measurement sets 512. It is a choice between two costs. A smaller batch shortens the pause in a burst, and a
/// larger one costs a little less a sample. The marks store's bench (`observe_cost_per_sample` in
/// `marks/store/tests/bench.rs`) was run with its `BATCH` set to each size on a heavily loaded development machine. It
/// measured about 39 microseconds a sample at 256, 32 at 512 and 28 at 1,024. A write of 512 samples there took about
/// 16 milliseconds. Only the ratios between these figures carry over to another machine.
pub(crate) const BATCH: usize = 512;
/// How many samples the sequencer may have in flight, 4,096. Past that number, a sample is dropped, and the sequencer
/// is never delayed.
pub(crate) const QUEUE: usize = 4096;
/// How often buffered samples flush, every second, so that a quiet market's latest mark reaches the cache.
pub(crate) const FLUSH_EVERY: Duration = Duration::from_secs(1);
/// How often a due backfill is attempted, one market at a time. The interval is 10 seconds, or 200 milliseconds in
/// tests.
const BACKFILL_EVERY: Duration = if cfg!(test) { Duration::from_millis(200) } else { Duration::from_secs(10) };
/// How long after a failed backfill the market is retried, 300 seconds. Each failure logs `marks_backfill_failed`, so
/// the alert is logged at most once every five minutes for each market. The alert router pages once while the
/// failures repeat within its quiet period, which is 15 minutes in production (`episode_quiet`). A retry under that
/// period therefore pages once for a market that keeps failing. A plan's per-minute rate limit (HTTP 429) has also
/// refilled several times by the retry. The alerts runbook states this wait.
const RETRY_AFTER: Duration = Duration::from_secs(300);

/// The state of the live samples that the task owns. It holds the queue's receiver, the write buffer, and the daily
/// snapshots' freezes read from the queue and not yet written. A backfill holds the task for minutes. The backfill
/// therefore receives `&mut Live`. It drains the queue between page fetches and during slow requests, so the queue
/// keeps draining while the backfill works. A sample is still dropped if the queue fills, as `QUEUE` says.
pub(crate) struct Live {
    pub samples: mpsc::Receiver<Report>,
    pub buffered: Vec<MarkSample>,
    /// When the buffer last flushed. A backfill maintains this deadline between pages.
    pub flushed_at: Instant,
    /// The freezes that the task writes once it next can, in order. Each freeze is written after the samples buffered
    /// before it. Each freeze carries the samples received after it and before the next freeze. `write_freezes`
    /// writes those samples after it has tried the freeze's copy, whether or not the copy was written, and before it
    /// tries the next freeze.
    pub freezes: Vec<(Freeze, Vec<MarkSample>)>,
}

/// What a member's start leaves for its marks cache to import once the node sequences. It holds the cache that the
/// member's earlier turn left, moved aside at activation, and the marks that its replica folded while it followed.
#[derive(Default)]
pub(crate) struct CatchUp {
    pub prior: Option<PathBuf>,
    pub folded: Option<MarkFold>,
}

/// Runs until the sequencer's samples end.
///
/// The task first imports a member's earlier history through `catch_up`, beside the sequencer. It then flushes live
/// mark reports. It also backfills each listed market that maps to a provider, until the market's marker on disk
/// records the depths and retentions that the config currently asks for. A restart therefore skips the markets whose
/// markers are current. A market whose backfill failed is retried after `RETRY_AFTER`.
/// Error cases:
/// - the catch-up fails or panics
/// - a provider client cannot be built
/// - a cache write fails
/// - the samples after a freeze cannot be written
/// - a freeze's thread panics
/// - the store cannot read what it holds of a market
/// - the listed markets cannot be queried
/// - the backfilled markets' markers cannot be read
/// - a backfill's depth is out of range
/// - a completed backfill's marker cannot be written
pub async fn run(
    store: Store,
    // This is a weak sender, because the task must never keep the sequencer's request channel open, or a shutdown
    // deadlocks. The sequencer would wait for this task's sender to drop, while this task waits for the sequencer's
    // marks sender to drop.
    sequencer: mpsc::WeakSender<Request>,
    backfill: Option<BackfillSection>,
    (sources, keys): (BTreeMap<MarketId, Source>, Keys),
    mut live: Live,
    catch_up: CatchUp,
) -> anyhow::Result<()> {
    let mut store = caught_up(store, catch_up, &mut live).await?;
    let providers = backfill.as_ref().map(|cfg| Providers::new(cfg, keys)).transpose()?;
    let mut flush = interval(FLUSH_EVERY);
    let mut backfill_tick = interval(BACKFILL_EVERY);
    let mut retry_at: BTreeMap<MarketId, Instant> = BTreeMap::new();
    loop {
        if !live.freezes.is_empty() {
            store = frozen(store, &mut live).await?;
        }
        tokio::select! {
            report = live.samples.recv() => {
                // When the queue has closed, the sequencer has stopped. Flush and end, in the same way as a shutdown.
                let Some(report) = report else {
                    write(&mut store, &mut live.buffered)?;
                    return Ok(());
                };
                live.take(report);
                if live.buffered.len() >= BATCH {
                    write(&mut store, &mut live.buffered)?;
                    live.flushed_at = Instant::now();
                }
            }
            _ = flush.tick() => {
                if !live.buffered.is_empty() {
                    write(&mut store, &mut live.buffered)?;
                    live.flushed_at = Instant::now();
                }
            }
            _ = backfill_tick.tick(), if providers.is_some() && backfill.is_some() => {
                backfill_due(
                    &mut store,
                    providers.as_ref().expect("armed by the guard"),
                    backfill.as_ref().expect("armed by the guard"),
                    &sources,
                    &sequencer,
                    &mut retry_at,
                    &mut live,
                )
                .await?;
            }
        }
    }
}

/// Imports `work`, a member's earlier history, into `store` on a blocking thread. Meanwhile, the function receives
/// the live samples into the buffer, so the sequencer's queue keeps draining. It writes none of
/// those samples before the catch-up ends, because they extend the chains that the catch-up writes below them. The
/// backlog then goes out one batch to a write, with the queue drained between writes.
/// Error cases:
/// - the catch-up fails or panics, as `Store::catch_up` describes
/// - a backlog write fails
async fn caught_up(mut store: Store, work: CatchUp, live: &mut Live) -> anyhow::Result<Store> {
    if work.prior.is_none() && work.folded.is_none() {
        return Ok(store);
    }
    let mut job = tokio::task::spawn_blocking(move || {
        store.catch_up(work.prior.as_deref(), work.folded)?;
        anyhow::Ok(store)
    });
    let mut open = true;
    let mut store = loop {
        tokio::select! {
            done = &mut job => break done.context("the marks catch-up stopped")??,
            report = live.samples.recv(), if open => match report {
                Some(report) => live.take(report),
                None => open = false,
            },
        }
    };
    while live.buffered.len() >= BATCH {
        let rest = live.buffered.split_off(BATCH);
        write(&mut store, &mut live.buffered)?;
        live.buffered = rest;
        while let Ok(report) = live.samples.try_recv() {
            live.take(report);
        }
        tokio::task::yield_now().await;
    }
    live.flushed_at = Instant::now();
    Ok(store)
}

/// Writes the frozen copy that each freeze in `live` asks for, through `Store::freeze_keeping`. Each copy is written
/// after the samples buffered before its freeze, and before any sample received after it. The function sends the
/// cache's committed anchors at that moment to the freeze's end.
///
/// The copy therefore holds the marks of the commands through its checkpoint and none after, however long a
/// backfill or a catch-up held the samples. The copy is written on a blocking thread. The queue is received into the
/// buffer meanwhile, so the sequencer's queue keeps draining. A copy that cannot be written is logged, and its end
/// receives nothing. The snapshot then carries no marks anchors.
/// Error cases:
/// - the buffered samples cannot be written
/// - the samples after a freeze cannot be written
/// - the copy's thread panics
async fn frozen(mut store: Store, live: &mut Live) -> anyhow::Result<Store> {
    write(&mut store, &mut live.buffered)?;
    live.flushed_at = Instant::now();
    let freezes = std::mem::take(&mut live.freezes);
    let mut job = tokio::task::spawn_blocking(move || {
        write_freezes(&mut store, freezes)?;
        anyhow::Ok(store)
    });
    let mut open = true;
    loop {
        tokio::select! {
            done = &mut job => return done.context("the marks freeze stopped")?,
            report = live.samples.recv(), if open => match report {
                Some(report) => live.take(report),
                None => open = false,
            },
        }
    }
}

/// Writes the frozen copies of `freezes` in order, through `Store::freeze_keeping`. For each freeze, the function sends
/// the anchors to the freeze's end, then writes the samples received after it, before the next freeze. A copy that
/// cannot be written is logged, and its end receives nothing. The samples after it are written either way.
/// Error cases:
/// - the samples after a freeze cannot be written
pub(super) fn write_freezes(store: &mut Store, freezes: Vec<(Freeze, Vec<MarkSample>)>) -> anyhow::Result<()> {
    for (Freeze { offset, reply, snapshots }, mut after) in freezes {
        match store.freeze_keeping(offset, snapshots.as_deref()) {
            Ok(frozen) => drop(reply.try_send(frozen)),
            Err(e) => warn!(seq = offset.seq, "no frozen marks cache for the daily snapshot at {offset}: {e:#}"),
        }
        write(store, &mut after)?;
    }
    Ok(())
}

impl Live {
    /// Returns the live state for `samples`, with nothing buffered yet.
    pub(crate) fn new(samples: mpsc::Receiver<Report>) -> Self {
        Self { samples, buffered: Vec::new(), flushed_at: Instant::now(), freezes: Vec::new() }
    }

    /// Buffers `report`'s sample, behind the last held freeze when there is one. When `report` is a freeze, the
    /// function holds it for the task to write after the samples received before it, and before those received after
    /// it.
    pub(crate) fn take(&mut self, report: Report) {
        match (report, self.freezes.last_mut()) {
            (Report::Sample(sample), Some((_, after))) => after.push(sample),
            (Report::Sample(sample), None) => self.buffered.push(sample),
            (Report::Freeze(freeze), _) => self.freezes.push((freeze, Vec::new())),
        }
    }
}

/// Flushes the buffered samples into the cache in one transaction.
/// Error cases:
/// - the cache rejects the write
fn write(store: &mut Store, buffered: &mut Vec<MarkSample>) -> anyhow::Result<()> {
    store.observe(buffered).context("writing live marks")?;
    buffered.clear();
    Ok(())
}

/// Backfills one listed market. A failed market is retried after `RETRY_AFTER`. Which market
/// is chosen is unspecified. The listing order decides, one market for each tick.
/// Error cases:
/// - the listed markets cannot be queried
/// - the store cannot read what it holds of a market
/// - a freeze's thread panics
/// - the backfilled markets' markers cannot be read
/// - a depth that the config asks for is out of range
/// - a completed backfill's marker cannot be written
/// - the cache rejects a write during the backfill
async fn backfill_due(
    store: &mut Store,
    providers: &Providers,
    cfg: &BackfillSection,
    sources: &BTreeMap<MarketId, Source>,
    sequencer: &mpsc::WeakSender<Request>,
    retry_at: &mut BTreeMap<MarketId, Instant>,
    live: &mut Live,
) -> anyhow::Result<()> {
    // When the sequencer's request channel has closed, the node is shutting down. There is no listing to query, and
    // nothing else to do.
    let Some(sequencer) = sequencer.upgrade() else { return Ok(()) };
    let (listed, engine_now, listings) = listed_markets(&sequencer).await?;
    // While `engine_now` is 0, no command has been sequenced, because genesis waits for trusted time. There is no
    // proven time to anchor on.
    if engine_now == 0 {
        return Ok(());
    }
    let done = store.backfilled().context("reading backfilled markets")?;
    for market in listed {
        let Some((source, listing)) = backfill::resolve(sources, &listings, market) else { continue };
        let Some(depths) = cfg.depths(source.venue) else { continue };
        let coverage = coverage(depths, store.retentions())?;
        // A market is done when the recorded backfill covers the depths and retentions that the config currently asks
        // for. A wider retention runs the backfill again, because the original seed pruned more.
        let covered = done.get(&market).is_some_and(|recorded| *recorded == coverage);
        if covered || retry_at.get(&market).is_some_and(|at| Instant::now() < *at) {
            continue;
        }
        match backfill::seed_market(providers, source, market, (cfg, listing), engine_now, store, live).await {
            Ok(seeded) => {
                info!(market, venue = source.venue.name(), symbol = %source.symbol, seeded, "marks backfilled from the provider");
                store
                    .mark_backfilled(market, source.venue.name(), &source.symbol, engine_now, coverage)
                    .context("recording the backfill")?;
                retry_at.remove(&market);
            }
            Err(e) if e.downcast_ref::<backfill::StoreFault>().is_some() => return Err(e),
            Err(e) => {
                warn!(alert = "marks_backfill_failed", market, venue = source.venue.name(), "{e:#}");
                retry_at.insert(market, Instant::now() + RETRY_AFTER);
            }
        }
        return Ok(());
    }
    Ok(())
}

/// Returns what a backfill at the depths `depth_1m`, `depth_1h` and `depth_1d` covers once the retentions `r` have
/// pruned it, in milliseconds.
/// Error cases:
/// - a depth is out of range
pub(crate) fn coverage(
    (depth_1m, depth_1h, depth_1d): crate::config::Depths,
    r: crate::history::marks::Retentions,
) -> anyhow::Result<Coverage> {
    let ms =
        |depth: Duration, name: &str| Millis::try_from(depth.as_millis()).with_context(|| format!("backfill {name}"));
    Ok(Coverage {
        depths: (ms(depth_1m, "depth_1m")?, ms(depth_1h, "depth_1h")?, ms(depth_1d, "depth_1d")?),
        retentions: (r.s1, r.m1, r.h1, r.d1),
    })
}

/// Returns the markets that the engine currently lists, in id order, with the engine's time and each market's
/// listing. The engine's time is the admitted timestamp that the backfill anchors its windows and pruning on, never
/// the host clock.
/// Error cases:
/// - the sequencer does not answer
async fn listed_markets(
    sequencer: &mpsc::Sender<Request>,
) -> anyhow::Result<(Vec<MarketId>, Millis, BTreeMap<MarketId, Listing>)> {
    let (reply, rx) = oneshot::channel();
    let query: Query = Box::new(move |engine: &engine_core::Engine| {
        let _ = reply.send((
            engine.markets().keys().copied().collect::<Vec<_>>(),
            engine.now(),
            backfill::listings(engine),
        ));
    });
    sequencer
        .send(Request::Query(query))
        .await
        .map_err(|_| anyhow::anyhow!("querying listed markets: the sequencer is gone"))?;
    rx.await.map_err(|_| anyhow::anyhow!("querying listed markets: the sequencer is gone"))
}
