//! This module owns the marks cache, the derived history of each market's index mark.
//!
//! The cache stores the history as OHLC buckets at several resolutions, in SQLite beside the account history index.
//! A bucket is one window of one resolution, identified by the window's start in milliseconds since the epoch. The
//! node serves the buckets at `/v1/markets/{id}/marks`, and `api::signing` signs the answers when it can.
//!
//! # Where the history comes from
//!
//! The cache is state that can be rebuilt, and the sequencer never sequences it. Five sources fill it:
//!
//! - A full recovery without `[snapshots]` seeds the cache from the log's replay, by the same derivation as the live
//!   index.
//! - A start from a daily snapshot imports the frozen copy of the cache at the snapshot's checkpoint. The snapshot's
//!   anchors vouch for that copy, and `store::Frozen` holds them. The start then replays the log after the checkpoint.
//! - Live commands keep the cache current.
//! - An optional provider backfill seeds the depth that a fresh log cannot have.
//! - A member's start imports the cache that its earlier turn left, and the marks that its replica folded while it
//!   followed (`run::caught_up`).
//!
//! Every bucket states whether it is log-derived or provider-seeded. A client can therefore weigh seeded history
//! against what the public log proves.
//!
//! # Tamper detection
//!
//! The buckets are chained. Each row records the bucket below it, and the row's authentication tag covers that
//! record. Each market and resolution pair has a chain head committed in memory at recovery re-derivation, which
//! anchors the index. A host that deletes, reorders or rolls back the cache while the node runs is therefore rejected
//! at serve time. The read over the broken span fails before anything is signed.
//!
//! This module does not sign the history that the node serves. `api::signing` signs the answers at
//! `/v1/markets/{id}/marks`, and it leaves an answer unsigned in the cases that it describes.

mod backfill;
pub(crate) mod fold;
pub(crate) mod follow;
pub(crate) mod run;
pub(crate) mod store;

pub(crate) use backfill::{Keys, Source, sources};
pub use store::Reader;
pub(crate) use store::Store;

use anyhow::Context;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use engine_core::Fixed;
use engine_core::types::{MarketId, Millis};
use serde::Serialize;
use tracing::warn;

use crate::config::{MarksSection, default_marks_retention_1h, default_marks_retention_1m, default_marks_retention_1s};

/// One mark that a command left. It holds the market, the sequencer's timestamp, and the market's index mark once the
/// command applied. The sequencer's timestamp is the time, in milliseconds since the epoch, that the sequencer
/// timestamped on the command.
pub(crate) type MarkSample = (MarketId, Millis, Fixed);

/// A message that the sequencer sends to the marks task, in the order in which the commands behind it become durable.
pub(crate) enum Report {
    /// A mark that a command left.
    Sample(MarkSample),
    /// A daily snapshot's freeze, which follows the marks of every command that its checkpoint covers.
    Freeze(Freeze),
}

/// A daily snapshot's request for a frozen copy of the cache at its checkpoint. `Store::freeze_keeping` writes the
/// copy. The request's offset identifies the copy. `reply` is the end to which the cache's committed anchors are sent
/// when the copy is written.
pub(crate) struct Freeze {
    pub offset: crate::log::Offset,
    pub reply: std::sync::mpsc::SyncSender<store::Frozen>,
    /// The directory of the daily snapshots. The newest snapshots it lists retain their frozen copies, as
    /// `Store::freeze_keeping` describes. It is `None` when there is no such directory, and the freeze then retains
    /// the newest three copies.
    pub snapshots: Option<std::path::PathBuf>,
}
/// The sink to which recovery's replay passes each changed mark, to seed the cache.
pub(crate) type MarkSink = Box<dyn FnMut(MarketId, Millis, Fixed)>;

/// A bucket width that the cache stores, each with its own retention. The storage tag is the value stored in the
/// `resolution` column, so a new resolution is only ever appended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Resolution {
    S1 = 0,
    M1 = 1,
    H1 = 2,
    D1 = 3,
}

impl Resolution {
    pub const ALL: [Resolution; 4] = [Resolution::S1, Resolution::M1, Resolution::H1, Resolution::D1];
    /// Returns the bucket width in milliseconds.
    pub const fn ms(self) -> Millis {
        match self {
            Resolution::S1 => 1_000,
            Resolution::M1 => 60_000,
            Resolution::H1 => 3_600_000,
            Resolution::D1 => 86_400_000,
        }
    }
    /// Returns the bucket that `ts` falls in. A bucket is identified by its window start, which orders buckets in time.
    pub fn bucket(self, ts: Millis) -> Millis {
        ts - ts.rem_euclid(self.ms())
    }
    /// Returns the wire name that the endpoint accepts and serves.
    pub const fn as_str(self) -> &'static str {
        match self {
            Resolution::S1 => "1s",
            Resolution::M1 => "1m",
            Resolution::H1 => "1h",
            Resolution::D1 => "1d",
        }
    }
    /// Returns the resolution for a storage tag. Returns `None` for a tag that no resolution uses.
    pub fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            0 => Some(Resolution::S1),
            1 => Some(Resolution::M1),
            2 => Some(Resolution::H1),
            3 => Some(Resolution::D1),
            _ => None,
        }
    }

    /// Returns the resolution for a wire name. Returns `None` for an unknown name.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "1s" => Some(Resolution::S1),
            "1m" => Some(Resolution::M1),
            "1h" => Some(Resolution::H1),
            "1d" => Some(Resolution::D1),
            _ => None,
        }
    }
}

/// Where a bucket's prices come from, either derived from the sequenced log or seeded from a provider's historical
/// candles. A bucket that a log mark has touched is log-derived, whatever seeded it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Provenance {
    LogDerived,
    SeededFromProvider,
}

impl Provenance {
    /// Returns the value that the store holds.
    pub const fn as_str(self) -> &'static str {
        match self {
            Provenance::LogDerived => "log_derived",
            Provenance::SeededFromProvider => "seeded_from_provider",
        }
    }
    /// Returns the provenance for a stored value. Returns `None` for an unknown value.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "log_derived" => Some(Provenance::LogDerived),
            "seeded_from_provider" => Some(Provenance::SeededFromProvider),
            _ => None,
        }
    }
}

/// One bucket of a market's marks, as the endpoint serves it, with the window start and its OHLC prices.
#[derive(Debug, PartialEq, Serialize)]
pub struct MarkEntry {
    /// The bucket's window start, in milliseconds since the epoch.
    pub ts: Millis,
    pub open: Fixed,
    pub high: Fixed,
    pub low: Fixed,
    pub close: Fixed,
    /// Whether this bucket is log-derived or provider-seeded.
    pub provenance: Provenance,
}

/// One page of a market's marks for one resolution, oldest first.
#[derive(Debug, PartialEq, Serialize)]
pub struct MarksPage {
    pub market: MarketId,
    pub resolution: &'static str,
    pub entries: Vec<MarkEntry>,
    /// The `from_ms` for the next, newer page, in milliseconds since the epoch. It is `None` when the window is
    /// exhausted.
    pub next: Option<Millis>,
    /// The most entries one response ever carries.
    pub max_limit: usize,
}

/// How long each resolution's buckets stay, in milliseconds, counted back from the newest mark written. A `None`
/// retention leaves a resolution unbounded.
#[derive(Debug, Clone, Copy)]
pub struct Retentions {
    pub s1: Millis,
    pub m1: Millis,
    pub h1: Millis,
    pub d1: Option<Millis>,
}

impl Retentions {
    /// Returns the policy that the defaults of the config's `[history.marks]` describe. The 1s buckets stay for 48
    /// hours, the 1m buckets for 60 days, the 1h buckets for 2 years, and the 1d buckets without limit.
    pub fn defaults() -> Self {
        let millis = |d: Duration| Millis::try_from(d.as_millis()).expect("default retentions fit milliseconds");
        Retentions {
            s1: millis(default_marks_retention_1s()),
            m1: millis(default_marks_retention_1m()),
            h1: millis(default_marks_retention_1h()),
            d1: None,
        }
    }

    /// Returns the policy that `section` gives, or the defaults when there is no section.
    /// Error cases:
    /// - a configured retention is too long to count in milliseconds
    pub fn of(section: Option<&MarksSection>) -> anyhow::Result<Self> {
        let Some(section) = section else { return Ok(Self::defaults()) };
        let millis = |d: Duration| Millis::try_from(d.as_millis()).context("too long to count in milliseconds");
        Ok(Retentions {
            s1: millis(section.retention_1s)?,
            m1: millis(section.retention_1m)?,
            h1: millis(section.retention_1h)?,
            d1: section.retention_1d_ms()?,
        })
    }

    /// Returns this policy's retention for `resolution`. Returns `None` for an unbounded resolution.
    pub fn of_resolution(self, resolution: Resolution) -> Option<Millis> {
        match resolution {
            Resolution::S1 => Some(self.s1),
            Resolution::M1 => Some(self.m1),
            Resolution::H1 => Some(self.h1),
            Resolution::D1 => self.d1,
        }
    }
}

/// Buffers the mark samples that recovery's replay produces, and flushes them to the cache in batches of `BATCH`
/// samples. The seeder also flushes the samples that remain when it is dropped. Seeding a long log therefore costs one
/// transaction for each batch, not one for each sample.
///
/// A seeder built by `Seeder::new` resets the cache's log-derived content on its first sample. Recovery then
/// re-derives exactly what the verified log proves, and nothing that a host wrote into those rows while the node was
/// stopped. A seeder built by `Seeder::extending` never resets. A write failure raises an alert and sets `failed`.
/// Recovery treats `failed` as a rejected boot, because the cache must never serve partially seeded history as if it
/// were complete.
pub(crate) struct Seeder {
    store: Rc<RefCell<Store>>,
    buffered: Vec<MarkSample>,
    reset: bool,
    failed: Rc<Cell<bool>>,
    /// Whether the seeder has tried to reset the log-derived content. The seeder sets it before the reset, and a failed
    /// reset leaves it set and also sets `failed`. The flag lets a recovery with no mark samples still reset the
    /// content through the caller.
    reset_done: Rc<Cell<bool>>,
}

/// How many samples `Seeder` buffers before one flush, 1,024. Recovery's replay can give the seeder millions of
/// samples, so a write for each batch spreads each transaction's fixed cost over many samples. The marks store's
/// bench (`observe_cost_per_sample` in `marks/store/tests/bench.rs`) was run with its `BATCH` set to each size on a
/// heavily loaded development machine. It measured about 32 microseconds a sample at 512, 28 at 1,024 and 28 at
/// 4,096. A larger batch therefore saves almost nothing. Only the replay waits on the seeder's writes, so the seeder
/// can use a larger batch than the live task (`BATCH` in `run.rs`).
const BATCH: usize = 1024;

impl Seeder {
    /// Returns a seeder that writes `store`, which recovery replays into. The seeder reports failure through `failed`
    /// and the attempted reset through `reset_done`.
    pub fn new(store: Rc<RefCell<Store>>, failed: Rc<Cell<bool>>, reset_done: Rc<Cell<bool>>) -> Self {
        Self { store, buffered: Vec::new(), reset: false, failed, reset_done }
    }

    /// Returns a seeder that extends `store`, resets nothing, and reports failure through `failed`. It serves a replay
    /// that continues from a daily snapshot's checkpoint, into the cache that the snapshot's frozen copy started.
    pub(crate) fn extending(store: Rc<RefCell<Store>>, failed: Rc<Cell<bool>>) -> Self {
        Self { store, buffered: Vec::new(), reset: true, failed, reset_done: Rc::new(Cell::new(true)) }
    }

    /// Buffers `sample`, and flushes the buffer when it reaches `BATCH`. On the first sample, a seeder built by `new`
    /// resets the log-derived content before it buffers the sample. A seeder built by `extending` resets nothing.
    pub fn sample(&mut self, sample: MarkSample) {
        if !self.reset {
            self.reset = true;
            self.reset_done.set(true);
            if let Err(e) = self.store.borrow_mut().reset_log_derived() {
                warn!(alert = "marks_seed_failed", "resetting the marks cache for re-derivation: {e:#}");
                self.failed.set(true);
            }
        }
        self.buffered.push(sample);
        if self.buffered.len() >= BATCH {
            self.flush();
        }
    }

    /// Writes the buffered samples in one transaction, and clears the buffer whether or not the write succeeded.
    fn flush(&mut self) {
        if self.buffered.is_empty() {
            return;
        }
        if let Err(e) = self.store.borrow_mut().observe(&self.buffered) {
            warn!(alert = "marks_seed_failed", "{e:#}");
            self.failed.set(true);
        }
        self.buffered.clear();
    }
}

impl Drop for Seeder {
    fn drop(&mut self) {
        self.flush();
    }
}

#[cfg(test)]
mod task_tests;
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_are_their_windows_start() {
        assert_eq!(Resolution::S1.bucket(1_792_489_875_714), 1_792_489_875_000);
        assert_eq!(Resolution::M1.bucket(1_792_489_875_714), 1_792_489_860_000);
        assert_eq!(Resolution::H1.bucket(1_792_489_875_714), 1_792_486_800_000);
        assert_eq!(Resolution::D1.bucket(1_792_489_875_714), 1_792_454_400_000);
        // A timestamp at a window's start is its own bucket. A negative time rounds down, and is not truncated toward
        // zero.
        assert_eq!(Resolution::M1.bucket(1_792_489_860_000), 1_792_489_860_000);
        assert_eq!(Resolution::S1.bucket(-1), -1_000);
    }

    #[test]
    fn wire_names_round_trip() {
        for resolution in Resolution::ALL {
            assert_eq!(Resolution::parse(resolution.as_str()), Some(resolution));
        }
        assert_eq!(Resolution::parse("5m"), None);
        assert_eq!(Provenance::parse(Provenance::LogDerived.as_str()), Some(Provenance::LogDerived));
        assert_eq!(Provenance::parse(Provenance::SeededFromProvider.as_str()), Some(Provenance::SeededFromProvider));
        assert_eq!(Provenance::parse("exchange_seeded"), None);
    }

    #[test]
    fn retention_defaults_match_the_config_defaults() {
        let defaults = Retentions::defaults();
        assert_eq!(defaults.s1, 48 * 3_600_000);
        assert_eq!(defaults.m1, 60 * 86_400_000);
        assert_eq!(defaults.h1, 2 * 365 * 86_400_000);
        assert_eq!(defaults.d1, None);
    }
}
