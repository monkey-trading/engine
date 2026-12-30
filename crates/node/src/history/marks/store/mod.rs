//! This module stores the marks cache on disk, in one SQLite file beside the account history index.
//!
//! The `marks` table holds one row for each market, resolution and bucket. Each row stores the bucket's OHLC prices,
//! its provenance, and a link that points to the bucket below it in the chained index that `chain` describes. A
//! sample received again therefore rewrites the same row. A host that deletes rows, or rolls rows back, breaks the
//! chain, and the next read that iterates over the chain detects the break.
//!
//! The `backfilled` table records which markets a provider backfill has completed, so that a restart does not fetch
//! them again.
//!
//! The host can rewrite the file. Every connection therefore runs SQLite in defensive mode, with triggers and views
//! turned off. A write of buckets and a page read each reject, inside their own transaction, a schema that this code
//! did not create.
//!
//! Nothing in the cache is authoritative. The log and the provider are.
//!
//! This module does not produce the mark samples. The marks task in `marks::run` passes them to it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;
use engine_core::Fixed;
use engine_core::types::{MarketId, Millis};
use rand::RngCore;
use rand::rngs::OsRng;
use rusqlite::{Connection, TransactionBehavior, params};
use tracing::{debug, warn};

mod auth;
mod catch_up;
mod chain;
mod frozen;
mod held;
mod import;
mod merge;
mod reader;
mod reset;
mod setup;

pub(crate) use auth::{ChainAnchor, ChainAnchors, ChainHead, Coverage};
use auth::{Epoch, Row, run_mac, tag};
pub(crate) use frozen::{Frozen, frozen_path};
pub(crate) use held::held_in_file;
pub use reader::Reader;

use crate::history::marks::fold::Folded;
use crate::history::marks::{MarkSample, Resolution, Retentions};

/// The HMAC-SHA256 authenticator under whose key the cache's rows are authenticated.
type Mac = hmac::Hmac<sha2::Sha256>;
use crate::history::store::{self, SchemaRow, read_only};

/// The name of the cache's SQLite file, in `history.dir`. SQLite stores its `-wal` and `-shm` files beside it.
pub const MARKS_FILE: &str = "marks.sqlite";
/// The schema version that this code writes, stored in the file's `user_version`. The versions differ as follows:
///
/// - Schema version 2 and later authenticate every row. The `tag` column holds an HMAC of the row's fields under the
///   enclave key. A row that the host rewrote, while the node was stopped or running, fails verification instead of
///   being served or merged.
/// - Schema version 3 and later chain the rows of each market and resolution into one index. The `prev_bucket`
///   column points to the bucket below the row, and the row's tag binds that link. A host that deletes, reorders or
///   rolls back buckets therefore breaks the chain, and the next read rejects it. Each pair also has a chain anchor,
///   its floor and head, committed in memory atomically with each write. The anchors reject a restored old snapshot
///   before any of it is served.
/// - In schema version 3, the links that each page read iterates over bind the rows strictly between an unchanged
///   floor and head. A full recovery without `[snapshots]` rewrites the rows that no bounded read spans. The next
///   bullet describes what schema version 4 adds.
/// - Schema version 4 adds `prev_tag`, the tag that the row below carried when this row was written. The row's tag
///   binds `prev_tag`, so a successor vouches for its predecessor's final content. A write that rewrites a row while
///   the row has a successor pins the row's tag in the committed anchors. An older authentic version of an interior
///   row is therefore rejected wherever it is served.
///
/// The `epoch` table holds the file's current random nonce. Rows are authenticated under a key
/// derived from that nonce, so a row captured in an earlier run does not verify in this one. The next run imports
/// this file's rows by verifying them under this file's nonce and re-tagging them under its own.
pub(crate) const SCHEMA_VERSION: i64 = 4;
pub(crate) const SCHEMA: &str = "
    CREATE TABLE marks (
        market INTEGER NOT NULL,
        resolution INTEGER NOT NULL,
        bucket INTEGER NOT NULL,
        open TEXT NOT NULL,
        high TEXT NOT NULL,
        low TEXT NOT NULL,
        close TEXT NOT NULL,
        provenance TEXT NOT NULL,
        prev_bucket INTEGER,
        tag BLOB NOT NULL,
        prev_tag BLOB,
        PRIMARY KEY (market, resolution, bucket)
    ) WITHOUT ROWID;
    CREATE INDEX marks_by_window ON marks (resolution, bucket);
    CREATE TABLE epoch (
        id INTEGER PRIMARY KEY CHECK (id = 0),
        nonce BLOB NOT NULL
    );
    CREATE TABLE backfilled (
        market INTEGER PRIMARY KEY,
        venue TEXT NOT NULL,
        symbol TEXT NOT NULL,
        at INTEGER NOT NULL,
        depth_1m INTEGER NOT NULL,
        depth_1h INTEGER NOT NULL,
        depth_1d INTEGER NOT NULL,
        retention_1s INTEGER NOT NULL,
        retention_1m INTEGER NOT NULL,
        retention_1h INTEGER NOT NULL,
        retention_1d INTEGER NOT NULL
    );
";
/// The query that reads a window of one pair's rows. Each row gives its bucket, OHLC prices, provenance, chain link
/// and tag, and the tag of the row below it that its tag binds, as stored.
const WINDOW: &str = "SELECT bucket, open, high, low, close, provenance, prev_bucket, tag, prev_tag FROM marks
    WHERE market = :market AND resolution = :resolution AND bucket >= :from AND bucket <= :to
    ORDER BY bucket ASC LIMIT :limit";
/// How long the marks writer's connection waits for another connection's lock before it fails, 5 seconds. Marks
/// pages are read with the history index's wait (`BUSY_TIMEOUT` in `history/store.rs`), which is the same. Both are
/// the wait that rusqlite sets on every connection it opens. With the write-ahead log, readers and the writer do not
/// wait for each other. A wait therefore comes only from rarer locks, such as the recovery of the write-ahead log
/// after a crash. A live write that waits longer ends the marks task, which stops the node. A seed write that waits
/// longer fails the start.
pub(crate) const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// The most pages read at once, 16, each on its own connection. A read past it waits for a permit and does not fail.
/// It is the same limit as the history index's (`MAX_READS` in `history/store.rs`), and no measurement sets it. It
/// limits the blocking threads and SQLite connections that page reads hold. At SQLite's default page cache of about
/// 2 MB a connection, it also limits their page caches to about 32 MB. A lower value would queue more requests under
/// load, and a higher one would let reads hold more threads and memory.
const MAX_READS: usize = 16;

/// The market, resolution, inclusive window and size of one page read.
struct PageQuery {
    market: MarketId,
    resolution: Resolution,
    from: Millis,
    to: Millis,
    limit: usize,
    max_limit: usize,
}

/// One stored row, as the code that maintains the chains reads it. The row holds its bucket, its stored content and
/// chain link, its tag, and the tag of the row below it that its tag binds.
pub(crate) struct SnapRow {
    pub bucket: Millis,
    pub open: String,
    pub high: String,
    pub low: String,
    pub close: String,
    pub provenance: String,
    pub prev: Option<Millis>,
    pub tag: [u8; 16],
    pub prev_tag: Option<[u8; 16]>,
}

impl SnapRow {
    /// Returns the row that a query over `bucket, open, high, low, close, provenance, prev_bucket, tag, prev_tag`
    /// returned, with those columns starting at index `first`.
    /// Error cases:
    /// - a column does not decode
    pub(crate) fn from_row(row: &rusqlite::Row<'_>, first: usize) -> rusqlite::Result<Self> {
        Ok(Self {
            bucket: row.get(first)?,
            open: row.get(first + 1)?,
            high: row.get(first + 2)?,
            low: row.get(first + 3)?,
            close: row.get(first + 4)?,
            provenance: row.get(first + 5)?,
            prev: row.get(first + 6)?,
            tag: row.get(first + 7)?,
            prev_tag: row.get(first + 8)?,
        })
    }

    /// Returns the row's fields that `tag` covers.
    pub(crate) fn fields(&self) -> Row<'_> {
        Row {
            open: &self.open,
            high: &self.high,
            low: &self.low,
            close: &self.close,
            provenance: &self.provenance,
            prev: self.prev,
            prev_tag: self.prev_tag,
        }
    }
}

/// Removes the cache file at `path` and its write-ahead side files, in the same way as `history::store` removes the
/// index. Startup uses this function to clear a seed file that a killed run left behind.
/// Error cases:
/// - a file exists but cannot be removed
pub(crate) fn discard_file(path: &Path) -> anyhow::Result<()> {
    store::discard(path)
}

/// One bucket seeded from a provider's history.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Seed {
    pub market: MarketId,
    pub resolution: Resolution,
    pub ts: Millis,
    pub open: Fixed,
    pub high: Fixed,
    pub low: Fixed,
    pub close: Fixed,
}

/// The one connection that writes the cache. The marks task owns it, and recovery seeds the cache through it before
/// the task starts.
pub struct Store {
    conn: Connection,
    path: PathBuf,
    retentions: Retentions,
    /// The authenticator that tags rows on write and verifies them on read. Its key is derived from the enclave key.
    mac: hmac::Hmac<sha2::Sha256>,
    /// The enclave's marks key, from which `mac` and every run key are derived. The store holds it to derive the run
    /// key of a rebuilt, reset or imported cache.
    mac_key: [u8; 32],
    /// The latest of the sequencer's timestamps, in milliseconds since the Unix epoch, from which any write in this
    /// process has pruned back. A backfill that began earlier prunes back from this time instead of its own. The
    /// backfill therefore cannot recreate buckets that a live flush has already expired.
    newest_seen: Millis,
    /// The schema that `SCHEMA` creates. A write of buckets checks the file against it.
    schema: Vec<SchemaRow>,
    /// The committed chain anchors. This store advances them when a write of buckets commits, and a page read checks
    /// against them.
    anchors: Arc<Mutex<ChainAnchors>>,
    /// Whether the cache holds the history it serves, shared with the cache's readers. The flag is false from `defer`
    /// until `catch_up` has imported a member's earlier history.
    ready: Arc<AtomicBool>,
}

impl Store {
    /// Returns a copy of the committed anchors. A transaction validates the pairs it touches against this copy before
    /// it moves their anchors.
    fn prior_anchors(&self) -> ChainAnchors {
        self.anchors.lock().expect("the marks chain anchors are never poisoned").clone()
    }

    /// Sets the committed anchors from every pair on disk.
    ///
    /// The store calls this function only at open, before any reader exists. In production the file is fresh when this
    /// function runs, and only tests reopen a file that holds rows. The recovery re-derivation that follows validates
    /// the file before the cache serves anything. Every later write merges in only the pairs it touched, read from its
    /// own transaction (see `anchor_updates` and `ChainAnchors::apply`).
    /// Error cases:
    /// - the pairs or their floors and heads cannot be read
    fn establish_anchors(&self) -> anyhow::Result<()> {
        let mut pairs = self
            .conn
            .prepare("SELECT market, resolution FROM marks GROUP BY market, resolution")
            .context("reading the marks pairs")?;
        let pairs = pairs
            .query_map([], |row| Ok((row.get::<_, MarketId>(0)?, row.get::<_, i64>(1)?)))
            .context("reading the marks pairs")?
            .collect::<Result<Vec<_>, _>>()
            .context("reading the marks pairs")?;
        let mut anchors = ChainAnchors::default();
        for (market, resolution) in pairs {
            let resolution =
                Resolution::from_tag(u8::try_from(resolution).context("a stored resolution is out of range")?)
                    .context("a stored resolution is out of range")?;
            if let Some(anchor) = chain::pair_anchor(&self.conn, market, resolution)? {
                anchors.insert((market, resolution), anchor);
            }
        }
        *self.anchors.lock().expect("the marks chain anchors are never poisoned") = anchors;
        Ok(())
    }

    /// Writes `samples`, the log-derived marks that commands left. The caller passes them in the order of their
    /// timestamps, and the write merges them in the order given.
    ///
    /// The write runs in one transaction, which holds the write lock from its start and first checks the schema. The
    /// transaction merges each sample into its bucket at every resolution, with these rules:
    ///
    /// - For a log-derived bucket, the open is unchanged. A bucket with no row, or a provider-seeded bucket, has its
    ///   open, high, low and close set to the sample.
    /// - The high and low widen to include the sample.
    /// - The close becomes the sample.
    /// - The bucket becomes log-derived. A provider-seeded bucket is replaced by the first log mark it receives.
    ///
    /// The transaction then drops the buckets older than the retention policy allows. It counts back from the newest
    /// sample, or from the latest time from which a write has pruned back, whichever is later.
    /// Error cases:
    /// - the file holds a schema this code did not create
    /// - the transaction fails
    /// - a pair's floor or head cannot be read
    /// - a pair does not match its committed anchor
    /// - a stored row fails authentication
    /// - a stored price does not parse
    /// - a chain link does not resolve
    /// - a row that the write builds on is not the version last written for that row
    /// - the prune cannot be planned or applied, as `plan_prune` and `apply_prune` list
    pub fn observe(&mut self, samples: &[MarkSample]) -> anyhow::Result<()> {
        let Some(&newest) = samples.iter().map(|(_, ts, _)| ts).max() else { return Ok(()) };
        let touched = samples
            .iter()
            .map(|&(market, _, _)| market)
            .flat_map(|market| Resolution::ALL.map(move |resolution| (market, resolution)))
            .collect();
        self.merged(touched, newest, |mac, tx, stmts| {
            for &(market, ts, mark) in samples {
                for resolution in Resolution::ALL {
                    merge::merge(mac, tx, stmts, market, resolution, resolution.bucket(ts), mark)?;
                }
            }
            Ok(())
        })
    }

    /// Writes `buckets`, a member's folded log-derived marks up to `newest`, in the same way as `observe` writes
    /// samples. `fold::MarkFold` produces the buckets. Each bucket is merged at its own resolution from its open, high,
    /// low and close, in that order. The bucket therefore ends as the samples it folded would have left it.
    /// Error cases:
    /// - as for `observe`
    pub(crate) fn observe_buckets(&mut self, buckets: &[Folded], newest: Millis) -> anyhow::Result<()> {
        let touched = buckets.iter().map(|&(market, resolution, ..)| (market, resolution)).collect();
        self.merged(touched, newest, |mac, tx, stmts| {
            for &(market, resolution, bucket, marks) in buckets {
                for mark in marks {
                    merge::merge(mac, tx, stmts, market, resolution, bucket, mark)?;
                }
            }
            Ok(())
        })
    }

    /// Runs one write that merges into the pairs in `touched` with `apply`. The write then prunes back from `newest`,
    /// or from the latest time from which a write has pruned back, whichever is later.
    /// Error cases:
    /// - as for `observe`
    fn merged(
        &mut self,
        mut touched: BTreeSet<(MarketId, Resolution)>,
        newest: Millis,
        apply: impl FnOnce(&Mac, &rusqlite::Transaction<'_>, &mut merge::MergeStmts<'_>) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let newest = newest.max(self.newest_seen);
        let prior = self.prior_anchors();
        let tx =
            self.conn.transaction_with_behavior(TransactionBehavior::Immediate).context("starting a marks write")?;
        store::check_schema(&tx, &self.schema, &self.path)?;
        // Validate, before the merge, every pair that the write can touch. These are the pairs it merges, and any pair
        // whose committed floor a prune would cut.
        touched.extend(chain::expiring_pairs(&prior, &self.retentions, newest));
        chain::check_anchors(&tx, &prior, &touched)?;
        let mut stmts = merge::MergeStmts::prepare(&tx, &prior, &touched)?;
        apply(&self.mac, &tx, &mut stmts)?;
        let mut rewrites = stmts.into_rewrites();
        let plan = chain::plan_prune(&tx, &self.retentions, newest, &touched)?;
        chain::apply_prune(&self.mac, &tx, &plan, &mut rewrites, &prior)?;
        let updates = chain::anchor_updates(&tx, &touched, &rewrites, false)?;
        drop(prior);
        // The commit and the publication of the anchors form one critical section.
        let mut anchors = self.anchors.lock().expect("the marks chain anchors are never poisoned");
        tx.commit().context("committing a marks write")?;
        anchors.apply(updates);
        self.newest_seen = newest;
        Ok(())
    }

    /// Seeds `rows`, provider candles converted into buckets, and adds only the buckets that the cache does not
    /// already hold. Seeded history never overwrites the prices of log-derived marks or of an earlier seed, though an
    /// existing row directly above an added bucket is re-linked to it. Returns how many rows were added.
    ///
    /// The seed drops buckets older than the retention policy allows. It counts back from `newest`, or from the latest
    /// time from which a write has pruned back, whichever is later. A seed that was read before a flush expired its
    /// buckets therefore does not recreate them.
    /// Error cases:
    /// - as for `observe`
    pub fn seed(&mut self, rows: &[Seed], newest: Millis) -> anyhow::Result<usize> {
        let newest = newest.max(self.newest_seen);
        let prior = self.prior_anchors();
        let tx =
            self.conn.transaction_with_behavior(TransactionBehavior::Immediate).context("starting a marks seed")?;
        store::check_schema(&tx, &self.schema, &self.path)?;
        let mut touched = chain::expiring_pairs(&prior, &self.retentions, newest);
        touched.extend(rows.iter().map(|row| (row.market, row.resolution)));
        chain::check_anchors(&tx, &prior, &touched)?;
        let (inserted, mut rewrites) = chain::seed(&self.mac, &tx, rows, &prior)?;
        let plan = chain::plan_prune(&tx, &self.retentions, newest, &touched)?;
        chain::apply_prune(&self.mac, &tx, &plan, &mut rewrites, &prior)?;
        let updates = chain::anchor_updates(&tx, &touched, &rewrites, false)?;
        // The pins are shared copy-on-write. Publishing while this write still holds the prior copy of the anchors
        // would copy the whole set of pins for a prune that drops one pin.
        drop(prior);
        let mut anchors = self.anchors.lock().expect("the marks chain anchors are never poisoned");
        tx.commit().context("committing a marks seed")?;
        anchors.apply(updates);
        self.newest_seen = newest;
        Ok(inserted)
    }

    /// Deletes every log-derived bucket. A recovery re-derivation then rebuilds exactly what the verified log proves,
    /// and nothing that the host wrote into those rows while the node was stopped.
    ///
    /// Provider-seeded buckets stay until a log mark replaces them. The chains over them re-link only over the rows
    /// that this delete removed. The cache draws a new run key and re-tags every surviving row under it. No row from
    /// before the reset therefore verifies after it, whatever the host captured. Readers are built after recovery, so
    /// no reader holds the key that the reset replaces.
    ///
    /// When the reset is rejected, the store rebuilds the derived cache from nothing.
    /// Error cases:
    /// - the cache file cannot be discarded or reopened
    pub fn reset_log_derived(&mut self) -> anyhow::Result<()> {
        if let Err(e) = self.try_reset_log_derived() {
            // The cache is derived, never authoritative. A chain that the reset rejects is host-altered state that the
            // verified log cannot vouch for, and the log and a configured backfill re-derive it. The store therefore
            // discards the file and starts empty, rather than rejecting the boot on state that can be rebuilt.
            warn!(alert = "marks_cache_rebuilt", "rebuilding the marks cache after a refused reset: {e:#}");
            let path = self.path.clone();
            store::discard(&path)?;
            *self = Self::create(&path, self.retentions, self.mac_key)
                .with_context(|| format!("rebuilding the marks cache after a refused reset: {e:#}"))?;
        }
        Ok(())
    }

    /// Deletes every log-derived bucket after validating the chains, as `reset.rs` describes.
    /// Error cases:
    /// - the transaction fails
    /// - the file holds a schema this code did not create
    /// - a stored row does not decode
    /// - a stored resolution is out of range
    /// - a stored row fails authentication
    /// - a chain link points to a bucket that nothing deleted
    /// - a pair's floor or head cannot be read
    /// - a pair does not match its committed anchor
    fn try_reset_log_derived(&mut self) -> anyhow::Result<()> {
        let prior = self.prior_anchors();
        let tx =
            self.conn.transaction_with_behavior(TransactionBehavior::Immediate).context("starting a marks reset")?;
        store::check_schema(&tx, &self.schema, &self.path)?;
        let mut epoch = Epoch::default();
        OsRng.fill_bytes(&mut epoch);
        let next = run_mac(&self.mac_key, &epoch);
        let (removed, updates) = reset::reset_log_derived(&self.mac, &next, &tx, &prior)?;
        tx.execute("UPDATE epoch SET nonce = ?1 WHERE id = 0", [epoch]).context("drawing the run nonce")?;
        let mut anchors = self.anchors.lock().expect("the marks chain anchors are never poisoned");
        tx.commit().context("committing a marks reset")?;
        anchors.apply(updates);
        drop(anchors);
        self.mac = next;
        debug!(removed, "log-derived marks reset for re-derivation");
        Ok(())
    }

    /// Returns the provider backfills completed so far, by market, with the coverage that each one recorded. A
    /// backfill runs again when the config asks for different depths. It also runs again when the retentions have
    /// grown past what the recorded backfill could leave behind.
    /// Error cases:
    /// - the markers cannot be read
    pub fn backfilled(&self) -> anyhow::Result<BTreeMap<MarketId, Coverage>> {
        let mut query = self
            .conn
            .prepare(
                "SELECT market, depth_1m, depth_1h, depth_1d, retention_1s, retention_1m, retention_1h, retention_1d
                 FROM backfilled",
            )
            .context("reading backfilled markets")?;
        let rows: Vec<[Millis; 8]> = query
            .query_map([], |row| {
                Ok([
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                ])
            })
            .context("reading backfilled markets")?
            .collect::<Result<_, _>>()
            .context("reading backfilled markets")?;
        rows.iter()
            .map(|row| {
                let market =
                    u32::try_from(row[0]).with_context(|| format!("a stored market {} is out of range", row[0]))?;
                let d1 = (row[7] >= 0).then_some(row[7]);
                Ok((market, Coverage { depths: (row[1], row[2], row[3]), retentions: (row[4], row[5], row[6], d1) }))
            })
            .collect()
    }

    /// Records that `market`'s backfill from `venue` for `symbol` completed at `at`, with the coverage `coverage`. The
    /// coverage holds the depths that the config asked for and the retentions that pruned the seed.
    /// Error cases:
    /// - the marker cannot be written
    pub fn mark_backfilled(
        &mut self,
        market: MarketId,
        venue: &str,
        symbol: &str,
        at: Millis,
        coverage: Coverage,
    ) -> anyhow::Result<()> {
        let d1 = coverage.retentions.3.unwrap_or(-1);
        self.conn
            .execute(
                "INSERT INTO backfilled
                     (market, venue, symbol, at, depth_1m, depth_1h, depth_1d, retention_1s, retention_1m, retention_1h, retention_1d)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT (market) DO UPDATE SET venue = excluded.venue, symbol = excluded.symbol,
                     at = excluded.at, depth_1m = excluded.depth_1m, depth_1h = excluded.depth_1h, depth_1d = excluded.depth_1d,
                     retention_1s = excluded.retention_1s, retention_1m = excluded.retention_1m,
                     retention_1h = excluded.retention_1h, retention_1d = excluded.retention_1d",
                params![
                    i64::from(market),
                    venue,
                    symbol,
                    at,
                    coverage.depths.0,
                    coverage.depths.1,
                    coverage.depths.2,
                    coverage.retentions.0,
                    coverage.retentions.1,
                    coverage.retentions.2,
                    d1,
                ],
            )
            .with_context(|| format!("recording the backfill of {market}"))?;
        Ok(())
    }
}

/// Returns the schema that `SCHEMA` creates, as `sqlite_schema` lists it.
pub(crate) fn expected_schema() -> Vec<SchemaRow> {
    let conn = Connection::open_in_memory().expect("SQLite opens an in-memory database");
    conn.execute_batch(SCHEMA).expect("the marks schema builds");
    store::schema_of(&conn).expect("an in-memory schema reads")
}

#[cfg(test)]
mod tests;
