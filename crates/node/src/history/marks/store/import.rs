//! This module imports a previous run's cache into the seed file. It imports the rows whose tags verify under that
//! file's run key, re-tagged under this run's key. It also imports the backfill markers of markets that lost no
//! rows. The provider-seeded rows and the markers are what the log cannot rebuild.
//!
//! This module does not import a daily snapshot's frozen copy. `frozen` imports that.

use std::path::Path;

use anyhow::Context;
use engine_core::types::Millis;
use rusqlite::{TransactionBehavior, params};
use tracing::warn;

use crate::history::marks::Resolution;
use crate::history::marks::store::auth::run_mac;
use crate::history::marks::store::setup::read_epoch;
use crate::history::marks::store::{Row, Store, chain, read_only, store, tag};

impl Store {
    /// Imports the cache at `prior`, which a previous run left.
    ///
    /// The import reads the rows whose tags verify under that file's own run key, and the backfill markers. Both go in
    /// with INSERT OR IGNORE, so log-derived rows that the replay will re-derive never overwrite what the log proves. A
    /// full recovery's reset deletes those rows, and a start with `[snapshots]` leaves them in place. Each imported row
    /// is re-tagged under this run's key. The prior run's versions of these rows therefore fail verification.
    ///
    /// Rows that the host altered, or that a run under another key wrote, fail verification. They are dropped with a
    /// warning and never imported. The backfill marker of each market that lost a row is dropped too, so a configured
    /// backfill seeds that market again. A prior file of another schema version is skipped, because this build cannot
    /// authenticate its rows. A configured backfill then seeds the rest again, and a full recovery re-derives what the
    /// log proves. The import runs in one transaction. The prior file is opened read-only and never modified.
    /// A prior file that cannot be opened or read is skipped with an alert, and the function returns 0.
    /// Error cases:
    /// - the destination's schema check fails
    /// - a pair's floor or head cannot be read
    /// - a pair does not match its committed anchor
    /// - an insert fails
    /// - the import's transaction cannot start or commit
    pub fn import_prior(&mut self, prior: &Path) -> anyhow::Result<usize> {
        if !prior.exists() {
            return Ok(0);
        }
        // The prior file is derived and can be rebuilt. Anything about it that cannot be read and authenticated makes
        // it unavailable, not a boot failure. Examples are a wrong schema and columns that do not decode. The log
        // re-derives what it proves, a configured backfill seeds the rest again, and activation replaces the file.
        let from = match read_only(prior) {
            Ok(from) => from,
            Err(e) => {
                warn!(
                    alert = "marks_prior_cache_dropped",
                    "the prior marks cache cannot be opened and is not imported: {e:#}"
                );
                return Ok(0);
            }
        };
        let version: i64 = match from.pragma_query_value(None, "user_version", |row| row.get(0)) {
            Ok(version) => version,
            Err(e) => {
                warn!(
                    alert = "marks_prior_cache_dropped",
                    "the prior marks cache cannot be read and is not imported: {e:#}"
                );
                return Ok(0);
            }
        };
        if version != super::SCHEMA_VERSION {
            warn!(
                alert = "marks_prior_cache_dropped",
                version, "the prior marks cache holds another schema; it is not imported and will be rebuilt"
            );
            return Ok(0);
        }
        let prior_mac = match read_epoch(&from) {
            Ok(epoch) => run_mac(&self.mac_key, &epoch),
            Err(e) => {
                warn!(
                    alert = "marks_prior_cache_dropped",
                    "the prior marks cache holds no run nonce and is not imported: {e:#}"
                );
                return Ok(0);
            }
        };
        let rows = {
            let mut stmt = match from.prepare(
                "SELECT market, resolution, bucket, open, high, low, close, provenance, prev_bucket, tag, prev_tag
                 FROM marks ORDER BY market, resolution, bucket",
            ) {
                Ok(stmt) => stmt,
                Err(e) => {
                    warn!(
                        alert = "marks_prior_cache_dropped",
                        "the prior marks cache cannot be read and is not imported: {e:#}"
                    );
                    return Ok(0);
                }
            };
            let mapped = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, Millis>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, Option<Millis>>(8)?,
                        row.get::<_, [u8; 16]>(9)?,
                        row.get::<_, Option<[u8; 16]>>(10)?,
                    ))
                })
                .context("reading the prior marks cache")?;
            match mapped.collect::<Result<Vec<_>, _>>() {
                Ok(rows) => rows,
                Err(e) => {
                    warn!(
                        alert = "marks_prior_cache_dropped",
                        "the prior marks cache cannot be read and is not imported: {e:#}"
                    );
                    return Ok(0);
                }
            }
        };
        let markers: Vec<(i64, String, String, [Millis; 8])> = {
            let mut stmt = match from.prepare(
                "SELECT market, venue, symbol, at, depth_1m, depth_1h, depth_1d, retention_1s, retention_1m, retention_1h, retention_1d FROM backfilled",
            ) {
                Ok(stmt) => stmt,
                Err(e) => {
                    warn!(alert = "marks_prior_cache_dropped", "the prior backfill markers cannot be read and are not imported: {e:#}");
                    return Ok(0);
                }
            };
            let mapped = stmt
                .query_map([], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        [
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                            row.get(6)?,
                            row.get(7)?,
                            row.get(8)?,
                            row.get(9)?,
                            row.get(10)?,
                        ],
                    ))
                })
                .context("reading the prior backfill markers")?;
            match mapped.collect::<Result<Vec<_>, _>>() {
                Ok(markers) => markers,
                Err(e) => {
                    warn!(
                        alert = "marks_prior_cache_dropped",
                        "the prior backfill markers cannot be read and are not imported: {e:#}"
                    );
                    return Ok(0);
                }
            }
        };
        let prior_anchors = self.prior_anchors();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("starting the prior marks import")?;
        store::check_schema(&tx, &self.schema, &self.path)?;
        let pairs: std::collections::BTreeSet<(u32, Resolution)> = rows
            .iter()
            .filter_map(|(market, resolution, ..)| {
                let market = u32::try_from(*market).ok()?;
                let resolution = Resolution::from_tag(u8::try_from(*resolution).ok()?)?;
                Some((market, resolution))
            })
            .collect();
        chain::check_anchors(&tx, &prior_anchors, &pairs)?;
        let mut imported = 0;
        let mut dropped = 0;
        // This set holds the markets with at least one dropped prior row. Their backfill markers are not imported, so
        // the backfill seeds what was lost again. A key change drops every row that the other key wrote, and with those
        // rows the markers of the markets they belonged to. A market with a marker and no rows loses nothing, so it
        // keeps its marker.
        let mut lost = std::collections::BTreeSet::new();
        {
            let mut insert = tx
                .prepare(
                    "INSERT OR IGNORE INTO marks (market, resolution, bucket, open, high, low, close, provenance, prev_bucket, tag, prev_tag)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                )
                .context("preparing the prior marks import")?;
            // This value holds the row imported last. The next row of its pair records that row's new tag.
            let mut below: Option<((u32, Resolution), Millis, [u8; 16])> = None;
            for (market, resolution, bucket, open, high, low, close, provenance, prev, stored, prev_tag) in rows {
                let resolution = match u8::try_from(resolution).ok().and_then(Resolution::from_tag) {
                    Some(resolution) => resolution,
                    None => {
                        dropped += 1;
                        lost.insert(market);
                        continue;
                    }
                };
                let market = match u32::try_from(market) {
                    Ok(market) => market,
                    Err(_) => {
                        dropped += 1;
                        lost.insert(market);
                        continue;
                    }
                };
                let expected = tag(
                    &prior_mac,
                    market,
                    resolution,
                    bucket,
                    &Row {
                        open: &open,
                        high: &high,
                        low: &low,
                        close: &close,
                        provenance: &provenance,
                        prev,
                        prev_tag,
                    },
                );
                if stored != expected {
                    dropped += 1;
                    lost.insert(i64::from(market));
                    continue;
                }
                // The row's link must point to the row imported just below it. Any other shape is a gap, which the
                // chain validation after the import rejects.
                let prev_tag = match (prev, below) {
                    (None, _) => None,
                    (Some(prev), Some((pair, bucket_below, tag_below)))
                        if pair == (market, resolution) && bucket_below == prev =>
                    {
                        Some(tag_below)
                    }
                    _ => prev_tag,
                };
                let stored = tag(
                    &self.mac,
                    market,
                    resolution,
                    bucket,
                    &Row {
                        open: &open,
                        high: &high,
                        low: &low,
                        close: &close,
                        provenance: &provenance,
                        prev,
                        prev_tag,
                    },
                );
                below = Some(((market, resolution), bucket, stored));
                imported += insert
                    .execute(params![
                        i64::from(market),
                        resolution as i64,
                        bucket,
                        open,
                        high,
                        low,
                        close,
                        provenance,
                        prev,
                        stored,
                        prev_tag
                    ])
                    .with_context(|| format!("importing the prior {market} {resolution:?} bucket at {bucket}"))?;
            }
        }
        {
            let mut insert = tx
                .prepare(
                    "INSERT OR IGNORE INTO backfilled
                         (market, venue, symbol, at, depth_1m, depth_1h, depth_1d, retention_1s, retention_1m, retention_1h, retention_1d)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                )
                .context("preparing the prior marker import")?;
            for (market, venue, symbol, [at, dm, dh, dd, rs, rm, rh, rd]) in markers {
                if lost.contains(&market) {
                    continue;
                }
                insert
                    .execute(params![market, venue, symbol, at, dm, dh, dd, rs, rm, rh, rd])
                    .context("importing a prior backfill marker")?;
            }
        }
        let updates = chain::anchor_updates(&tx, &pairs, &Default::default(), false)?;
        let mut anchors = self.anchors.lock().expect("the marks chain anchors are never poisoned");
        tx.commit().context("committing the prior marks import")?;
        anchors.apply(updates);
        if dropped > 0 {
            warn!(
                alert = "marks_prior_rows_dropped",
                dropped,
                markets = lost.len(),
                "the prior marks cache held rows that fail authentication; they and their markets' backfill markers \
                 were not imported, so the backfill seeds those markets again"
            );
        }
        Ok(imported)
    }

    /// Checkpoints the write-ahead log into the database file, so the cache is one file that
    /// activation can move into place.
    /// Error cases:
    /// - the checkpoint fails
    pub fn checkpoint(&self) -> anyhow::Result<()> {
        let busy: i64 = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
            .context("checkpointing the marks cache")?;
        anyhow::ensure!(busy == 0, "the marks cache checkpoint did not complete");
        Ok(())
    }
}
