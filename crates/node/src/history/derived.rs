//! This module supplies the rows that a command derives and the log does not carry (`Engine::take_derived`).
//!
//! A command derives two kinds of row:
//!
//! - A rollover derives one `financing` row for each position. The rollover's logged `financing_applied` event
//!   covers those rows. Rollovers derive these rows in protocol version `V80` and later.
//! - A command that pays a strike's settlement derives one `binary_payout` row for each holder it pays. The
//!   command's logged `binary_settled` event for that strike covers those rows. Commands derive these rows in
//!   protocol version `V107` and later.
//!
//! # Where the rows are stored
//!
//! The newest commands' rows stay in memory (`DerivedRows`). The sequencer stores each command's rows as it applies
//! the command, and recovery's replay seeds them. The history index reads a command's rows from memory. The
//! financing and payout endpoints also prove an account's rows against the logged roots from memory.
//!
//! Memory holds the rows of the newest `RETAINED` commands that derive rows. That is a week of rollovers and
//! settlements when each expiry is paid by one command. It is less when an expiry's holders take several commands.
//! An index that falls behind by up to that much still finds the rows in memory. A rotation member's index falls
//! behind in this way between its turns, and so does an index that restarts.
//!
//! The history writes each command's rows to disk as it indexes them (`RowsStore`), and stores them for its
//! retention. A member's replica does the same as it follows. The endpoints prove an older row from there, and an
//! index resuming from an older turn finds its rows there.
//!
//! The index may read a command back from the log after the command's rows have left memory. It then reads the
//! rows from that store. Failing that, it replays the log in an engine of its own (`Deriver`). The replay starts
//! from the newest daily snapshot that the node holds from before the command, or from genesis. A stop ends the replay,
//! and the replay pages a Warning.
//!
//! This module does not store the rows on disk or choose where a replay starts. `derived::store` stores them, and
//! `derived::start` chooses the start.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use anyhow::{Context, bail, ensure};
use engine_core::binary::{BinaryPayoutRow, PayoutsTree};
use engine_core::eip712::B256;
use engine_core::event::Event;
use engine_core::financing::{ChargesTree, FinancingRow};
use engine_core::types::{MarketId, Millis};
use engine_core::{DerivedOutput, Engine};
use prometheus_client::metrics::counter::Counter;
use tokio::sync::watch;
use tracing::warn;

use crate::history::binaries::BinaryTerms;
use crate::log::{CommandEntry, LogEntry, LogReader, Manifest, Offset, Stop};

mod start;
pub(crate) use start::{apply_logged, engine_from, goes_on};
mod store;
pub(crate) use store::RowsStore;

/// How many commands' derived rows stay in memory, 16. That covers a week of daily rollovers and daily settlements,
/// while each expiry is paid by one command.
///
/// A rollover's rows take about 21 MB at the launch book's 440k positions. A command that pays binary holders takes
/// at most 3 MB, because it pays at most `MAX_BINARY_PAYOUTS_PER_COMMAND` holders, 50k.
pub(crate) const RETAINED: usize = 16;

/// One command's derived rows, shared without a copy.
pub(crate) type Rows = Arc<DerivedOutput>;

/// One rollover's `financing_applied` event among its command's logged events, and where its rows sit among the
/// command's derived rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Aggregate {
    /// The event's index among the command's logged events.
    pub index: u32,
    pub at: Millis,
    pub root: B256,
    /// The index of the aggregate's first row. The aggregate covers `positions` rows from there.
    pub first: usize,
    pub positions: usize,
}

/// One strike's `binary_settled` event among its command's logged events, and where its rows sit among the
/// command's derived payout rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Settlement {
    /// The event's index among the command's logged events.
    pub index: u32,
    pub market: MarketId,
    pub root: B256,
    /// The index of the settlement's first payout row. The settlement covers `holders` rows from there.
    pub first: usize,
    pub holders: usize,
}

/// One command's derived rows, and the aggregates and settlements that cover them, in order.
#[derive(Clone, Debug)]
pub(crate) struct Derived {
    pub aggregates: Vec<Aggregate>,
    pub settlements: Vec<Settlement>,
    pub rows: Rows,
    /// Each aggregate's tree over its rows. The first read that needs the trees builds them.
    trees: Arc<OnceLock<Vec<ChargesTree>>>,
    /// Each settlement's tree over its rows. The first read that needs the trees builds them.
    payout_trees: Arc<OnceLock<Vec<PayoutsTree>>>,
}

/// The newest `RETAINED` commands' derived rows, by seq.
#[derive(Clone, Debug, Default)]
pub(crate) struct DerivedRows(BTreeMap<u64, Derived>);

/// A command that the history index receives, with its derived rows.
#[derive(Clone, Debug)]
pub(crate) struct Taken {
    pub command: CommandEntry,
    pub derived: Option<Rows>,
}

/// Finds the derived rows of each command that the history index receives, and stores them. It looks in these places,
/// in order:
///
/// - the rows in memory, while they still hold the command's rows;
/// - the rows stored on disk;
/// - a replay of the log, from the newest daily snapshot before the command or from the log's start.
///
/// The replay is held while the index reads commands whose rows are gone from memory.
pub(crate) struct Deriver {
    kept: watch::Receiver<DerivedRows>,
    /// The log that a replay reads, and the frontier that the log's writer has published. It is `None` where every
    /// command's rows stay in memory until the index receives them.
    log: Option<(PathBuf, watch::Receiver<Manifest>)>,
    /// The directory of the node's daily snapshots, from which a replay starts.
    snapshots: Option<PathBuf>,
    replay: Option<Replay>,
    /// Whether the history has stopped. Setting it ends a replay between two entries.
    stop: Arc<AtomicBool>,
    /// Where each command's rows are written as the index receives them, and read once memory lacks them.
    store: Option<Arc<RowsStore>>,
    /// The count of replays that start from the log's start rather than from a snapshot (`full_replays`).
    replays: Counter,
    /// The strikes' questions, collected from each command that the index receives.
    terms: Option<Arc<BinaryTerms>>,
}

/// A guard that sets its flag when dropped. A history task that ends, or is aborted, therefore stops its deriver's
/// replay.
pub(crate) struct StopOnDrop(pub Arc<AtomicBool>);

/// A replay of the log from a daily snapshot's checkpoint or from the log's start. It applies each command to an
/// engine of its own.
struct Replay {
    reader: LogReader,
    engine: Engine,
}

impl Drop for StopOnDrop {
    /// Sets the flag.
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

impl Derived {
    /// Returns `rows`, the derived rows of the command at `seq`, with the aggregates and settlements in the
    /// command's logged `events` that cover them. Returns `None` when there are no rows.
    /// Error cases:
    /// - the rows are not those that the events' aggregates and settlements cover, which means the engine broke
    ///   its contract
    pub(crate) fn of(seq: u64, events: &[Event], rows: DerivedOutput) -> anyhow::Result<Option<Self>> {
        let (aggregates, settlements) = (aggregates(events)?, settlements(events)?);
        let covered = counts(&aggregates, &settlements);
        let derived = (rows.financing.len(), rows.binary_payouts.len());
        ensure!(covered == derived, "seq {seq} derived {derived:?} rows, not the {covered:?} its events cover");
        Ok((!rows.is_empty()).then(|| Self {
            aggregates,
            settlements,
            rows: Arc::new(rows),
            trees: Arc::default(),
            payout_trees: Arc::default(),
        }))
    }

    /// Returns the rows that `aggregate`, one of this command's aggregates, covers.
    pub(crate) fn rows_of(&self, aggregate: &Aggregate) -> &[FinancingRow] {
        &self.rows.financing[aggregate.first..aggregate.first + aggregate.positions]
    }

    /// Returns the rows that `settlement`, one of this command's settlements, covers.
    pub(crate) fn payouts_of(&self, settlement: &Settlement) -> &[BinaryPayoutRow] {
        &self.rows.binary_payouts[settlement.first..settlement.first + settlement.holders]
    }

    /// Returns the derived rows in the same way as `of`, for rows read from where the host can change them. Each
    /// aggregate's and settlement's tree over its rows must give the root that its event logs. Returns `None` in the
    /// same case as `of`.
    /// Error cases:
    /// - as for `of`
    /// - a tree's root is not its event's root
    pub(crate) fn checked(seq: u64, events: &[Event], rows: DerivedOutput) -> anyhow::Result<Option<Self>> {
        let Some(derived) = Self::of(seq, events, rows)? else { return Ok(None) };
        for (aggregate, tree) in derived.aggregates.iter().zip(derived.trees()) {
            ensure!(tree.root() == aggregate.root, "seq {seq}'s stored rows miss the root at {}", aggregate.index);
        }
        for (settlement, tree) in derived.settlements.iter().zip(derived.payout_trees()) {
            ensure!(tree.root() == settlement.root, "seq {seq}'s stored rows miss the root at {}", settlement.index);
        }
        Ok(Some(derived))
    }

    /// Returns each aggregate's tree over its rows, in order. The first call builds the trees, which takes a pass
    /// over every row.
    pub(crate) fn trees(&self) -> &[ChargesTree] {
        self.trees
            .get_or_init(|| self.aggregates.iter().map(|aggregate| ChargesTree::new(self.rows_of(aggregate))).collect())
    }

    /// Returns each settlement's tree over its rows, in order. The first call builds the trees.
    pub(crate) fn payout_trees(&self) -> &[PayoutsTree] {
        self.payout_trees.get_or_init(|| {
            self.settlements.iter().map(|settlement| PayoutsTree::new(self.payouts_of(settlement))).collect()
        })
    }
}

impl DerivedRows {
    /// Stores `derived`, the derived rows of the command at `seq`. The oldest rows are dropped once more than
    /// `RETAINED` commands' rows are stored.
    pub(crate) fn keep(&mut self, seq: u64, derived: Derived) {
        self.0.insert(seq, derived);
        while self.0.len() > RETAINED {
            self.0.pop_first();
        }
    }

    /// Returns the derived rows of the command at `seq`, if they are stored.
    pub(crate) fn get(&self, seq: u64) -> Option<&Derived> {
        self.0.get(&seq)
    }
}

impl Deriver {
    /// Returns a deriver that reads rows from `kept`. It reads the rows that `kept` does not hold from a replay of the
    /// log in `log`.
    pub(crate) fn new(kept: watch::Receiver<DerivedRows>, log: Option<(PathBuf, watch::Receiver<Manifest>)>) -> Self {
        Self {
            kept,
            log,
            snapshots: None,
            replay: None,
            stop: Arc::default(),
            store: None,
            replays: Counter::default(),
            terms: None,
        }
    }

    /// Returns this deriver, which also records each command's strike listings in `terms`.
    pub(crate) fn with_terms(self, terms: Arc<BinaryTerms>) -> Self {
        Self { terms: Some(terms), ..self }
    }

    /// Records the strike listings of `command`, which the index receives next, in the strikes' terms.
    ///
    /// The terms may stop short of the command before `command`. The log on the host is then read from where the
    /// terms stop, for the listings in between. When the terms hold no command yet, they are first seeded with the
    /// live strikes of the newest daily snapshot before `command`. A listing that cannot be read raises a Warning,
    /// and the rows that the listing would have described then go without a question.
    fn observe_terms(&self, command: &CommandEntry) {
        let Some(terms) = &self.terms else { return };
        let seq = command.sequenced.seq;
        let from = match terms.through() {
            Some(through) if seq <= through => return,
            Some(through) => through + 1,
            None => {
                let engine = engine_from(self.snapshots.as_deref(), |listing| listing.seq < seq);
                terms.seed(&engine);
                engine.last_seq().map_or(0, |last| last + 1)
            }
        };
        if from < seq
            && let Some((dir, _)) = &self.log
        {
            let read = crate::log::read_from(dir, from, |entry| {
                let LogEntry::Command(logged) = entry else { return Ok(()) };
                let at = logged.sequenced.seq;
                if at < from {
                    return Ok(());
                }
                if at >= seq {
                    return Err(Stop.into());
                }
                terms.fold(at, logged.events.as_deref().unwrap_or_default());
                Ok(())
            });
            if let Err(e) = read
                && !e.is::<Stop>()
            {
                warn!(seq, "the strikes listed before this command cannot be read from the log: {e:#}");
            }
        }
        terms.fold(seq, command.events.as_deref().unwrap_or_default());
    }

    /// Returns this deriver, whose replays start from the daily snapshots in `dir`, when `dir` is given.
    pub(crate) fn with_snapshots(self, dir: Option<PathBuf>) -> Self {
        Self { snapshots: dir, ..self }
    }

    /// Returns the flag that, when set, stops this deriver's replay and the writer's wait for the index's lock.
    pub(super) fn stop_flag(&self) -> Arc<AtomicBool> {
        self.stop.clone()
    }

    /// Returns this deriver, whose replay ends once `stop` is set.
    pub(crate) fn stopped_by(self, stop: Arc<AtomicBool>) -> Self {
        Self { stop, ..self }
    }

    /// Returns this deriver, which stores each command's rows in `store` and counts each replay in `replays`.
    pub(crate) fn storing(self, store: Arc<RowsStore>, replays: Counter) -> Self {
        Self { store: Some(store), replays, ..self }
    }

    /// Returns a deriver for commands that derive no rows. It stores no rows and reads no log.
    #[cfg(test)]
    pub(crate) fn none() -> Self {
        Self::new(watch::channel(DerivedRows::default()).1, None)
    }

    /// Returns the derived rows of `command`, which the log holds and the history index receives next, and writes them
    /// to the store. Returns `None` when the command's logged events cover no rows.
    ///
    /// Rows gone from memory come from the store when its file gives the logged aggregates. Otherwise they come
    /// from a replay in an engine of its own. The replay is held only while the index receives commands older than the
    /// oldest command whose rows are in memory.
    /// Error cases:
    /// - the rows are gone from memory and from the store, and there is no log to replay
    /// - the replay fails or is stopped (`Replay::rows`)
    /// - the rows found are not those that the logged aggregates cover
    pub(crate) fn rows(&mut self, command: &CommandEntry) -> anyhow::Result<Option<Rows>> {
        self.observe_terms(command);
        let seq = command.sequenced.seq;
        let (kept, oldest) = {
            let kept = self.kept.borrow();
            (kept.get(seq).map(|derived| derived.rows.clone()), kept.0.keys().next().copied())
        };
        if oldest.is_some_and(|oldest| seq >= oldest) {
            // Every later command's rows are in memory, unless the index falls behind again.
            self.replay = None;
        }
        let expected = covered(command.events.as_deref().unwrap_or_default())?;
        if expected == (0, 0) {
            return Ok(None);
        }
        let rows = match kept {
            Some(rows) => rows,
            None => match self.stored(command) {
                Some(rows) => return Ok(Some(rows)),
                None => Arc::new(self.replayed(command)?),
            },
        };
        let derived = (rows.financing.len(), rows.binary_payouts.len());
        ensure!(derived == expected, "seq {seq} has {derived:?} derived rows, not the {expected:?} its events cover");
        if let Some(store) = &self.store
            && let Err(e) = store.record(seq, command.sequenced.ts, &rows)
        {
            warn!(
                alert = "financing_rows_unstored",
                seq, "the financing and payout reads cannot prove these rows: {e:#}"
            );
        }
        Ok(Some(rows))
    }

    /// Returns `command` with its derived rows (`rows`), for the authenticated history's batch. Returns `None` when
    /// the history's stop ended a replay of the log, which leaves the command to the next start.
    /// Error cases:
    /// - as for `rows`, unless the history stopped
    pub(crate) fn taken(&mut self, command: &CommandEntry) -> anyhow::Result<Option<Taken>> {
        match self.rows(command) {
            Ok(derived) => Ok(Some(Taken { derived, command: command.clone() })),
            Err(_) if self.stop.load(Ordering::Acquire) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Returns `command`'s rows from the store, when its file gives the aggregates that `command` logs. Returns `None`
    /// in four cases:
    ///
    /// - the node keeps no store;
    /// - the store holds no rows for `command`;
    /// - the store's file for `command` cannot be read;
    /// - the stored rows are not the logged ones.
    fn stored(&self, command: &CommandEntry) -> Option<Rows> {
        match self.store.as_ref()?.derived(command) {
            Ok(found) => found.map(|derived| derived.rows),
            Err(e) => {
                let seq = command.sequenced.seq;
                warn!(seq, "the stored rows are not the logged ones, so the log is replayed: {e:#}");
                None
            }
        }
    }

    /// Returns `command`'s rows from a replay of the log. The replay held from an earlier call is used when both of
    /// these hold:
    ///
    /// - it is behind `command`;
    /// - it is not behind the newest daily snapshot before `command`.
    ///
    /// Otherwise a new replay opens from that snapshot, or from the log's start.
    /// Error cases:
    /// - there is no log to replay
    /// - the replay fails or is stopped (`Replay::rows`), as when it starts before the first segment on this host
    ///   (`log::NotLocal`)
    fn replayed(&mut self, command: &CommandEntry) -> anyhow::Result<DerivedOutput> {
        let seq = command.sequenced.seq;
        let (dir, manifest) = self.log.as_ref().with_context(|| format!("no rows kept for seq {seq}"))?;
        let snapshots = self.snapshots.as_deref();
        let replay = match self.replay.take() {
            Some(replay) if goes_on(replay.engine.last_seq(), seq, snapshots) => replay,
            _ => {
                let engine = engine_from(snapshots, |listing| listing.seq < seq);
                let from = engine.last_seq().map_or(0, |last| last + 1);
                warn!(
                    alert = "history_rows_replayed",
                    seq, "re-deriving a command's rows by replaying the log from seq {from}"
                );
                if from == 0 {
                    self.replays.inc();
                }
                // The index reads the same segments. A command before the snapshot that this node started from is
                // therefore derived from the host's segments, in the same way as the index reads it from them.
                let reader = LogReader::open(dir, Offset::start_of(from), manifest.clone())?;
                Replay { reader, engine }
            }
        };
        self.replay.insert(replay).rows(command, &self.stop)
    }

    /// Returns how many changed keys the replay's engine holds, if a replay is held.
    #[cfg(test)]
    pub(crate) fn replay_changes(&self) -> Option<usize> {
        self.replay.as_ref().map(|replay| replay.engine.changed_key_count())
    }
}

impl Replay {
    /// Applies the log's commands up to and including `command`, and returns the rows that `command` derives.
    /// Error cases:
    /// - the log cannot be read
    /// - the log ends before `command`
    /// - a command does not apply
    /// - the command's logged events differ from what the engine gives (`apply_logged`)
    /// - the log holds another command at `command`'s seq
    /// - `stop` is set
    fn rows(&mut self, command: &CommandEntry, stop: &AtomicBool) -> anyhow::Result<DerivedOutput> {
        let seq = command.sequenced.seq;
        while let Some((_, entry)) = self.reader.next_entry()? {
            ensure!(!stop.load(Ordering::Acquire), "history stopped while re-deriving the rows of seq {seq}");
            let LogEntry::Command(logged) = entry else { continue };
            let at = logged.sequenced.seq;
            apply_logged(&mut self.engine, &logged)?;
            if at == seq {
                ensure!(logged == *command, "the log holds another command at seq {seq}");
                return Ok(self.engine.take_derived());
            }
        }
        bail!("the log ends before seq {seq}, whose derived rows the history index takes")
    }
}

/// Returns the events that the history index stores for `command`, in order. The command's logged events come
/// first. Its derived rows follow, as the `financing` events and then the `binary_payout` events they stand for. A
/// derived row's index is therefore past every logged event's index.
pub(crate) fn indexed<'a>(
    command: &'a CommandEntry,
    derived: Option<&'a Rows>,
) -> impl Iterator<Item = Cow<'a, Event>> {
    let rows = derived.into_iter().flat_map(|rows| {
        let financing = rows.financing.iter().map(|row| Cow::Owned(row.event()));
        financing.chain(rows.binary_payouts.iter().map(|row| Cow::Owned(row.event())))
    });
    command.events.iter().flatten().map(Cow::Borrowed).chain(rows)
}

/// Returns how many rows `events`, one command's logged events, cover, as financing rows and then payout rows.
/// Error cases:
/// - a count does not fit this machine's words
pub(crate) fn covered(events: &[Event]) -> anyhow::Result<(usize, usize)> {
    Ok(counts(&aggregates(events)?, &settlements(events)?))
}

/// Returns how many rows `aggregates` and `settlements` cover.
fn counts(aggregates: &[Aggregate], settlements: &[Settlement]) -> (usize, usize) {
    let financing = aggregates.iter().map(|aggregate| aggregate.positions).sum();
    (financing, settlements.iter().map(|settlement| settlement.holders).sum())
}

/// Returns the settlements among `events`, one command's logged events, with where their rows sit.
/// Error cases:
/// - a count does not fit this machine's words
fn settlements(events: &[Event]) -> anyhow::Result<Vec<Settlement>> {
    let mut first = 0;
    let mut out = Vec::new();
    for (index, event) in events.iter().enumerate() {
        let Event::BinarySettled(settled) = event else { continue };
        let holders = usize::try_from(settled.holders).context("settlement holders")?;
        let index = u32::try_from(index).context("settlement index")?;
        out.push(Settlement { index, market: settled.market, root: settled.payouts_root, first, holders });
        first += holders;
    }
    Ok(out)
}

/// Returns the aggregates among `events`, one command's logged events, with where their rows sit.
/// Error cases:
/// - a count does not fit this machine's words
fn aggregates(events: &[Event]) -> anyhow::Result<Vec<Aggregate>> {
    let mut first = 0;
    let mut out = Vec::new();
    for (index, event) in events.iter().enumerate() {
        let Event::FinancingApplied { at, root, positions, .. } = event else { continue };
        let positions = usize::try_from(*positions).context("aggregate positions")?;
        let index = u32::try_from(index).context("aggregate index")?;
        out.push(Aggregate { index, at: *at, root: *root, first, positions });
        first += positions;
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
