//! Reading the log and the history index it must match before anything is written.

use std::sync::Arc;

use anyhow::Context;
use engine_core::types::AccountId;
use tracing::{error, warn};

use crate::checkpoints::setup::Setup;
use crate::config::NodeConfig;
use crate::daily_snapshots::History;
use crate::history::HistoryPlan;
use crate::log::Checkpoint;
use crate::log_heads::StartupHeads;
use crate::log_heads::setup::Pending;
use crate::metrics::Metrics;
use crate::node::marks;
use crate::node::member::Replica;
use crate::node::ready::Ready;
use crate::sequencer::replay::SnapshotRefused;
use crate::sequencer::{ReplayedLog, Sequencer};
use crate::stats::Stats;
use crate::tee::EnclaveKey;

/// The log a start recovered, with what it checks and continues beside it.
pub(super) struct Recovered {
    pub log: ReplayedLog,
    pub history: HistoryPlan,
    /// The posted log head's startup check and poster, with `[log_heads]`.
    pub pending: Option<Pending>,
    /// The checkpoint at the vault's finalized seq, as the log holds it.
    pub anchor: Option<Checkpoint>,
    /// The dashboard record the replay fed.
    pub stats: Stats,
}

/// The log this start runs from: a member's replica, which the tail handover left at the predecessor's
/// final checkpoint, finished with what the member read before it connected (`ready`), or the log on
/// disk, from a cache or replayed in full against the signer history `setup` reads.
/// Error cases:
/// - see `from_replica` and `read_log_and_history_authorities`, or the dashboard record cannot be read
pub(super) async fn recover(
    cfg: &NodeConfig,
    (key, store): (&Arc<EnclaveKey>, Option<&crate::tee::sealing::KeyStore>),
    setup: Option<&Setup>,
    marks: &marks::MarksStartup,
    replica: Option<(Replica, &Ready)>,
    metrics: &Metrics,
) -> anyhow::Result<Recovered> {
    let posted_seq = setup.and_then(|setup| setup.posted_seq);
    if let Some((replica, ready)) = replica {
        let parent = setup.map(|setup| setup.parent);
        let promoted = ready.promoted.is_some();
        let (log, pending) = from_replica(cfg, key, parent, replica.follower, (ready.heads, promoted))?;
        let anchor = ready.anchor.clone();
        let from = fresh_start(cfg, &log, &replica.history).await?;
        let history = replica.history.fresh_from(from);
        return Ok(Recovered { log, history, pending, anchor, stats: replica.stats });
    }
    // A start from a daily snapshot reads no log before its checkpoint; none means a whole replay. Without
    // `[snapshots]` it is chosen now, so the dashboard record and the marks cache start from the history it carries;
    // with them a recovery cache comes first, and one is chosen only for the cache's pass over the log's prefix,
    // the record and the cache then starting at the cache's, or at the log's start when no cache is taken.
    let mut start = match cfg.snapshots {
        Some(_) => None,
        None => snapshot::chosen(cfg, key, setup).await,
    };
    // The dashboard record recovery rebuilds from the log's replay and the sequencer then continues.
    let stats = Stats::new(cfg).context("stats")?;
    // From a daily snapshot, the record and the marks cache start at its checkpoint, from the history it carries.
    match start.as_mut() {
        Some(start) => {
            let history = History::read(start.snapshot.history.take().as_deref());
            match history.stats {
                Some(record) => stats.restore(record),
                None => stats.restart(),
            }
            marks.import_frozen(start.snapshot.offset, history.marks.as_ref());
        }
        None => {
            marks.import_live().inspect_err(|e| error!(alert = "marks_cache_failed", "refusing to serve: {e:#}"))?
        }
    }
    let marks = marks.shared.as_ref().expect("the marks store opens at startup");
    let start = match cfg.snapshots {
        Some(_) => futures_util::future::Either::Left(snapshot::chosen(cfg, key, setup)),
        None => futures_util::future::Either::Right(std::future::ready(start)),
    };
    // Read only for a replay of the log, from its start or the snapshot's: a cache's suffix replays under
    // this node's key alone.
    let authorities = async |from| {
        let mut history = super::signer_history::load(setup, &cfg.node.log_dir, from)
            .await
            .inspect_err(|e| error!(alert = "checkpoint_startup_failed", "refusing to serve: {e:#}"))?;
        history.own_pq = Some(key.pq_public_key().clone());
        anyhow::Ok(history)
    };
    let mut anchor = None;
    let observe = |entry: &crate::log::LogEntry| {
        if let crate::log::LogEntry::Checkpoint(cp) = entry
            && posted_seq == Some(cp.seq)
        {
            anchor = Some(cp.clone());
        }
    };
    let (parent, handed) = (setup.map(|setup| setup.parent), super::keys::handed_anchor(store));
    let (log, history, pending) =
        read_log_and_history_authorities(cfg, (key, handed), (parent, start), authorities, marks, &stats, observe)
            .await?;
    // Counted once it has run, as every full replay is: a snapshot's start replays only the suffix
    // past it, and one that fell back replayed the whole log.
    if log.snapshot_seq.is_none() {
        metrics.full_replays.inc();
    }
    let replayed = log.replayed.recovery_anchor_work.as_ref().map(|work| &work.checkpoint);
    let anchor = start_anchor(posted_seq, anchor, replayed);
    let from = fresh_start(cfg, &log, &history).await?;
    let history = history.fresh_from(from);
    Ok(Recovered { log, history, pending, anchor, stats })
}

/// Returns the checkpoint a start anchors on at the vault's finalized seq `posted`. `replayed` is the recovery's anchor,
/// the checkpoint the replay held to the vault's record there. It is a checkpoint entry or a rebuilt link, and never a
/// copy the vault replaced with another key's (`Replay::replaced`), so a signed one is taken. `observed` is the last
/// checkpoint entry the log holds at `posted`, which may be such a copy. It stands in where the replay's anchor is
/// unsigned, as the state at a vault checkpoint the log holds no entry for (#595). It also stands in where the replay
/// took no anchor there.
pub(crate) fn start_anchor(
    posted: Option<u64>,
    observed: Option<crate::log::Checkpoint>,
    replayed: Option<&crate::log::Checkpoint>,
) -> Option<crate::log::Checkpoint> {
    let replayed = replayed.filter(|checkpoint| Some(checkpoint.seq) == posted);
    match replayed {
        Some(checkpoint) if !checkpoint.signature.is_empty() => Some(checkpoint.clone()),
        replayed => observed.or_else(|| replayed.cloned()),
    }
}

/// The posted head `capture` bound to the history the daily snapshot `start` carries
/// (`log_heads::prefix::under_daily`), reading the log from a head older than the links the snapshot carries; the
/// segments the local window removed since the head are put back from the archive first, as a head that stopped
/// posting for longer than the window needs.
/// Error cases:
/// - as `under_daily`, or the segments it reads cannot be put back (`archive::restore_whole`)
async fn under_daily(
    cfg: &NodeConfig,
    capture: Option<crate::log_heads::Head>,
    start: &crate::daily_snapshots::Signed,
) -> anyhow::Result<Option<engine_core::types::Millis>> {
    let dir = &cfg.node.log_dir;
    match crate::log_heads::prefix::under_daily(dir, capture, start) {
        Err(e) if e.is::<crate::log::NotLocal>() && crate::archive::restore_whole(cfg, dir).await? > 0 => {
            crate::log_heads::prefix::under_daily(dir, capture, start)
        }
        bound => bound,
    }
}

/// Where a new or discarded history index takes `cfg`'s log, `log` as recovered, from: where the host holds what it
/// re-derives, once the log's oldest segments left the host, the segments from there put back first when `history`
/// rebuilds and the host lacks them (`archive::history_start`), or the log's start. One look at the first segment's
/// file decides it for a log the host holds whole, so a member's start from its replica reads nothing the log's size
/// sets.
/// Error cases:
/// - the segments the rebuilt index takes cannot be put back
async fn fresh_start(
    cfg: &NodeConfig,
    log: &ReplayedLog,
    history: &crate::history::HistoryPlan,
) -> anyhow::Result<Option<u64>> {
    let view = log.manifest_view();
    crate::archive::history_start(cfg, &view, |from| history.resumes_from(from))
        .await
        .inspect_err(|e| error!(alert = "history_recovery_failed", "refusing to serve: {e:#}"))
}

/// A member's replica as the recovered log, finished at the vault's finalized checkpoint `parent`
/// under this node's key, with the posted log heads `heads` the member read before it connected; a
/// promoted member's (`promoted`) under the standby key the promotion installed, which has signed no
/// checkpoint yet.
/// Nothing replays or reads the chain. The marks cache keeps the log-derived rows it holds from this
/// member's earlier holdings, extended by the sequencer's live reports from here.
/// Error cases:
/// - the replica does not finish (see `LiveReplay::into_log`), or the log heads' poster cannot be
///   built
fn from_replica(
    cfg: &NodeConfig,
    key: &Arc<EnclaveKey>,
    parent: Option<crate::log::CheckpointParent>,
    follower: crate::standby::Follower,
    (heads, promoted): (Option<StartupHeads>, bool),
) -> anyhow::Result<(ReplayedLog, Option<Pending>)> {
    let pending = heads.map(|heads| crate::log_heads::setup::pending(cfg, key, heads)).transpose()?;
    let posted = pending.as_ref().and_then(Pending::posted).map(|head| head.seq);
    let signer = AccountId(key.address());
    let log = match promoted {
        true => follower.into_promoted_log(parent, signer, posted),
        false => follower.into_log(parent, signer, posted),
    };
    let log = log.inspect_err(|e| error!(alert = "log_recovery_failed", "refusing to serve: {e:#}"))?;
    Ok((log, pending))
}

/// Replays with independently finalized historical signer evidence before any persisted mutation,
/// from a verified recovery cache when `[snapshots]` is configured, or from the daily snapshot `start` gives,
/// if any, seeding the marks cache through `marks`: re-derived from the log's start, or extended from the
/// snapshot's, where the cache and `stats` stand at its checkpoint already. `start` is awaited only for a replay
/// of the log, or for a cache's pass over the log's prefix, which may start from it. `authorities` gives that
/// evidence, from the daily snapshot's offset and checkpoint when one is taken, awaited only for a replay of the
/// log. The on-chain posted log head is read before the log replays: the rollback check binds to the link the
/// replay captures at the posted seq, never a second pass over the host's files, or, for a head at or under the
/// daily snapshot's checkpoint, to the history the snapshot carries. A daily snapshot the replay cannot go on from at
/// all (`SnapshotRefused`) is paged as Warning `snapshot_start_refused`, and the whole log replays instead.
/// Error cases:
/// - history, log, authenticated signer history, the posted-head read or its binding, or the marks cache fails
pub(super) async fn read_log_and_history_authorities(
    cfg: &NodeConfig,
    (key, handed): (&Arc<EnclaveKey>, Option<crate::tee::keys::Head>),
    (parent, start): (
        Option<crate::log::CheckpointParent>,
        impl Future<Output = Option<crate::daily_snapshots::Signed>>,
    ),
    authorities: impl AsyncFn(Option<super::signer_history::Start>) -> anyhow::Result<crate::checkpoints::SignerHistory>,
    marks: &std::rc::Rc<std::cell::RefCell<crate::history::marks::Store>>,
    stats: &Stats,
    mut observe: impl FnMut(&crate::log::LogEntry),
) -> anyhow::Result<(ReplayedLog, HistoryPlan, Option<crate::log_heads::setup::Pending>)> {
    let signer = Some(AccountId(key.address()));
    // A node that cannot read the posted head cannot bound its log's rollback window: refuse
    // before replaying, let alone writing.
    let pending = crate::log_heads::setup::read_posted(cfg, key)
        .await
        .inspect_err(|e| error!(alert = "log_heads_startup_failed", "refusing to serve: {e:#}"))?;
    let capture = pending.as_ref().and_then(crate::log_heads::setup::Pending::posted);
    recover_tail(cfg, key, (parent, handed.clone(), capture, None))?;
    // Every replay of this enclave's own log holds the MACs in its runs of writes to its journal.
    let journal = own_journal(cfg, key, (parent, handed.clone(), capture, None))?;
    let authorities = async |from| {
        let mut history = authorities(from).await?;
        history.own_journal = Some(Box::new(journal.clone()));
        anyhow::Ok(history)
    };
    if cfg.snapshots.is_some() {
        // Snapshot recovery replays the authenticated suffix only and attaches no marks sink, so the
        // cache keeps the rows it imported and the provider backfill gives the depth they lack.
        let recovery_failed = |e: &anyhow::Error| error!(alert = "log_recovery_failed", "refusing to serve: {e:#}");
        // A cache with no head posted passes over the log's prefix to the vault's finalized checkpoint, from the
        // daily snapshot when there is one.
        let prefix_pass = cfg.log_heads.is_some() && capture.is_none() && parent.is_some_and(|p| p.has_checkpoint);
        let (mut start, mut chosen) = (Some(start), None);
        if prefix_pass && let Some(start) = start.take() {
            chosen = start.await;
        }
        let trust = (signer, Some(key.pq_public_key().clone()), Some(journal.clone()));
        let cached =
            Sequencer::read_paired_cache(cfg, trust, parent, Some(stats), capture, chosen.as_ref(), &mut observe)
                .inspect_err(recovery_failed)?;
        let (log, plan) = match cached {
            Some(recovered) => recovered,
            // With no cache to take, the history index is rebuilt from the whole log, which this start then
            // replays whole too, so the history it indexes is the log it verified.
            None => {
                // That whole log includes the segments a local window removed before `[snapshots]` was set.
                crate::archive::restore_whole(cfg, &cfg.node.log_dir).await.inspect_err(recovery_failed)?;
                let (authorities, stats) = (authorities(None).await?, Some(stats.clone()));
                Sequencer::replay_paired_log(cfg, signer, parent, authorities, stats, capture, observe)
                    .inspect_err(recovery_failed)?
            }
        };
        authenticate_read(cfg, key, (parent, handed.clone(), capture, None), &log)?;
        return Ok((log, HistoryPlan::authenticated(plan)?, pending));
    }
    let start = start.await;
    let file = start.as_ref().map(|start| (start.path.clone(), start.snapshot.offset.seq));
    let trust = (signer, parent, capture);
    let (log, check) = match replay(cfg, trust, start, &authorities, marks, stats, &mut observe).await {
        // A snapshot the replay cannot go on from at all leaves the record, the marks cache and the history plan as
        // they were before the replay read any entry: the whole replay starts the record over and re-derives the
        // cache's log-derived rows.
        Err(refused) if refused.is::<SnapshotRefused>() => {
            let (file, seq) = file.expect("only a start from a daily snapshot is refused");
            warn!(
                alert = "snapshot_start_refused",
                seq,
                "the start does not go on from daily snapshot {}: {refused:#}; the whole log replays",
                file.display()
            );
            replay(cfg, trust, None, &authorities, marks, stats, &mut observe).await?
        }
        read => read?,
    };
    authenticate_read(cfg, key, (parent, handed, capture, None), &log)?;
    Ok((log, check, pending))
}

/// What outside the log vouches for in it at a start: the vault's checkpoint `parent`, the checkpoint `handed` that the
/// sealed keys carry as a handover's final one or that a promotion fixed, the posted log head `posted`, and the end of
/// the copy a promoted member's sealed keys name, `end`.
pub(super) type Anchored = (
    Option<crate::log::CheckpointParent>,
    Option<crate::tee::keys::Head>,
    Option<crate::log_heads::Head>,
    Option<crate::tee::keys::SealedEnd>,
);

/// This enclave's journal key and deployment, and the anchors `anchored` names.
/// Error cases:
/// - the config's vault is no address
fn journal_trust(
    cfg: &NodeConfig,
    key: &EnclaveKey,
    (parent, handed, posted, end): Anchored,
) -> anyhow::Result<(crate::log::JournalKey, crate::log::CheckpointDomain, crate::log::journal::frontier::Anchors)> {
    let vault = parent.filter(|parent| parent.has_checkpoint).map(|parent| (parent.seq, parent.root));
    let handed = handed.map(|head| head.root.parse().map(|root| (head.seq, root))).transpose();
    let handed = handed.context("the sealed keys' final checkpoint has a root that is no hash")?;
    let checkpoints: Vec<_> = vault.into_iter().chain(handed).collect();
    let ends: Vec<_> = end.map(|end| (end.offset(), end.link, end.lines)).into_iter().collect();
    let named = checkpoints.iter().map(|(seq, _)| *seq).chain(posted.map(|head| head.seq));
    let named = named.chain(ends.iter().map(|(at, ..)| at.seq)).max();
    let domain = crate::log::CheckpointDomain { chain_id: cfg.custody.chain_id, vault: cfg.custody.vault.parse()? };
    Ok((key.journal_mac_key(), domain, crate::log::journal::frontier::Anchors { checkpoints, named, ends }))
}

/// Cuts the log's tail past the last entry this enclave wrote and verifies (`log::journal::frontier`), before anything
/// replays it, unless an anchor outside the log (`Anchored`) names a later seq. Then it changes nothing and refuses
/// to serve under Critical `log_tail_unauthenticated`, as it does for a line the enclave never writes.
/// Error cases:
/// - the log cannot be read or cut, its unauthenticated tail is anchored (`TailUnauthenticated`), or a line it reads
///   is malformed (`LogMalformed`)
pub(super) fn recover_tail(cfg: &NodeConfig, key: &EnclaveKey, anchored: Anchored) -> anyhow::Result<()> {
    use crate::log::journal::frontier::{Own, TailUnauthenticated};
    let (journal, domain, anchors) = journal_trust(cfg, key, anchored)?;
    let own = Own { key: &journal, signer: AccountId(key.address()), pq: key.pq_public_key(), domain };
    match crate::log::journal::frontier::recover_tail(&cfg.node.log_dir, &own, &anchors) {
        Ok(None) => Ok(()),
        Ok(Some(cut)) => {
            warn!(
                after = ?cut.after,
                through = %cut.through,
                entries = cut.entries,
                "cut the log's tail this enclave did not write or never made durable"
            );
            Ok(())
        }
        Err(e) if e.is::<TailUnauthenticated>() || e.is::<crate::log::LogMalformed>() => {
            error!(alert = "log_tail_unauthenticated", "refusing to serve: {e:#}");
            Err(e)
        }
        Err(e) => {
            error!(alert = "log_recovery_failed", "refusing to serve: {e:#}");
            Err(e)
        }
    }
}

/// This enclave's journal, which its own recovery's replay holds every MAC in a run of its writes to, from the end the
/// sealed keys name, if any, with the checkpoints `anchored` names (`frontier::OwnJournal`).
/// Error cases:
/// - as `journal_trust`
pub(super) fn own_journal(
    cfg: &NodeConfig,
    key: &EnclaveKey,
    anchored: Anchored,
) -> anyhow::Result<crate::log::journal::frontier::OwnJournal> {
    let (journal, domain, anchors) = journal_trust(cfg, key, anchored)?;
    let ends = anchors.ends.iter().map(|(at, link, _)| (*at, *link)).collect();
    let (signer, anchored) = (AccountId(key.address()), anchors.checkpoints);
    Ok(crate::log::journal::frontier::OwnJournal { key: journal, domain, signer, ends, anchored })
}

/// Requires the replay's own read of the log to have ended where this enclave's journal or an anchor authenticates
/// it, with every MAC in a run of its writes verified (`frontier::authenticate_end`): the host may write the log
/// between the cut and the replay. Otherwise it refuses to serve under Critical `log_tail_unauthenticated`, and the
/// next start cuts the tail again.
/// Error cases:
/// - the read ended unauthenticated (`EndUnauthenticated`)
fn authenticate_read(cfg: &NodeConfig, key: &EnclaveKey, anchored: Anchored, log: &ReplayedLog) -> anyhow::Result<()> {
    let origin = &log.replayed.origin;
    let (tail, end, lines, broken) = (origin.tail(), origin.end(), log.log.lines(), origin.journal_broken());
    authenticate_tail(cfg, key, anchored, &crate::log::journal::frontier::ReadEnd { tail, end, lines, broken })
}

/// `authenticate_read` of a read that ended at `read`, as a promoted member's rebuilt replica's.
/// Error cases:
/// - as `authenticate_read`
pub(super) fn authenticate_tail(
    cfg: &NodeConfig,
    key: &EnclaveKey,
    anchored: Anchored,
    read: &crate::log::journal::frontier::ReadEnd<'_>,
) -> anyhow::Result<()> {
    let (journal, domain, anchors) = journal_trust(cfg, key, anchored)?;
    let own = crate::log::journal::frontier::Own {
        key: &journal,
        signer: AccountId(key.address()),
        pq: key.pq_public_key(),
        domain,
    };
    crate::log::journal::frontier::authenticate_end(read, &own, &anchors)
        .inspect_err(|e| error!(alert = "log_tail_unauthenticated", "refusing to serve: {e:#}"))
        .map_err(anyhow::Error::from)
}

/// The log replayed without `[snapshots]`, from the daily snapshot `start` when one is given or else from its start,
/// against the signer evidence `authorities` gives from there, with the history plan checked against it; the marks
/// cache's log-derived rows extended from the snapshot's or re-derived from the log's start through `marks`, and the
/// dashboard record `stats` going on from where the caller put it at the snapshot or started over.
/// Error cases:
/// - the snapshot cannot be gone on from at all (`SnapshotRefused`), before any entry is read
/// - the posted head's binding to the snapshot's history, the signer evidence, the history plan, the replay or the
///   marks cache fails, each but the first paged as it fails
async fn replay(
    cfg: &NodeConfig,
    (signer, parent, capture): (
        Option<AccountId>,
        Option<crate::log::CheckpointParent>,
        Option<crate::log_heads::Head>,
    ),
    start: Option<crate::daily_snapshots::Signed>,
    authorities: &impl AsyncFn(Option<super::signer_history::Start>) -> anyhow::Result<crate::checkpoints::SignerHistory>,
    marks: &std::rc::Rc<std::cell::RefCell<crate::history::marks::Store>>,
    stats: &Stats,
    mut observe: impl FnMut(&crate::log::LogEntry),
) -> anyhow::Result<(ReplayedLog, HistoryPlan)> {
    // A whole replay reads the segments the local window removed, which the archive holds.
    if start.is_none() {
        crate::archive::restore_whole(cfg, &cfg.node.log_dir)
            .await
            .inspect_err(|e| error!(alert = "log_recovery_failed", "refusing to serve: {e:#}"))?;
    }
    let from = start.as_ref().map(|start| {
        let prior = start.snapshot.carried.as_ref().map(|carried| carried.checkpoint_signers.clone());
        (start.snapshot.offset, start.snapshot.checkpoint.clone(), prior.unwrap_or_default())
    });
    // A head at or under the snapshot's checkpoint, which the replay after it never reaches, is bound to the history
    // the snapshot carries.
    let posted_ts = match &start {
        Some(start) => under_daily(cfg, capture, start)
            .await
            .inspect_err(|e| error!(alert = "log_recovery_failed", "refusing to serve: {e:#}"))?,
        None => None,
    };
    let authorities = authorities(from).await?;
    let history_failed = |e: &anyhow::Error| error!(alert = "history_recovery_failed", "refusing to serve: {e:#}");
    let mut check = HistoryPlan::open(&cfg.history).inspect_err(history_failed)?;
    // From a daily snapshot, the replay extends the cache its frozen copy started; from the log's start, it
    // re-derives every log-derived row.
    let (sink, seeding, reset_done) = match start {
        Some(_) => {
            let (sink, seeding) = marks::extending_sink(marks);
            (sink, seeding, None)
        }
        None => {
            let (sink, seeding, reset_done) = marks::recovery_sink(marks);
            (sink, seeding, Some(reset_done))
        }
    };
    let domain =
        Some(crate::log::CheckpointDomain { chain_id: cfg.custody.chain_id, vault: cfg.custody.vault.parse()? });
    let (dir, capture, workers) = (&cfg.node.log_dir, capture.map(|posted| posted.seq), cfg.node.replay_workers);
    let observing = |entry: &crate::log::LogEntry| {
        check.observe(entry);
        observe(entry);
    };
    let start_seq = start.as_ref().map(|start| start.snapshot.offset.seq);
    let mut log = match start {
        Some(start) => {
            let trust = (domain, signer, parent);
            let (sink, stats) = (Some(sink), Some(stats.clone()));
            Sequencer::read_log_starting(start, dir, trust, authorities, observing, sink, stats, capture, workers)
        }
        None => Sequencer::read_log_with_authorities(
            dir,
            domain,
            signer,
            parent,
            authorities,
            observing,
            Some(sink),
            Some(stats.clone()),
            capture,
            workers,
        ),
    }
    .inspect_err(|e| {
        if !e.is::<SnapshotRefused>() {
            error!(alert = "log_recovery_failed", "refusing to serve: {e:#}");
        }
    })?;
    log.replayed.ts_at = log.replayed.ts_at.or(posted_ts);
    if let Some(seq) = start_seq {
        check.observe_before(dir, seq);
    }
    // A replay that never moved a mark still resets: the cache must not serve another log's rows.
    if reset_done.is_some_and(|done| !done.get()) {
        marks.borrow_mut().reset_log_derived().context("resetting the marks cache for re-derivation")?;
    }
    anyhow::ensure!(!seeding.get(), "seeding the marks cache from the log failed");
    Ok((log, check))
}

mod snapshot;

#[cfg(test)]
pub(crate) mod history_tests;
#[cfg(test)]
mod own_seal_tests;
#[cfg(test)]
mod tail_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod window_tests;
