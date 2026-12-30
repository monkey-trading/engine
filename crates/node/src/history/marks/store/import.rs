//! Importing a previous run's cache into the seed file: the rows whose authentication tags verify
//! under that file's run key, re-tagged under this run's, and the backfill markers of markets that
//! lost none — the provider-seeded rows and the markers being what the log cannot rebuild.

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
    /// Imports the cache at `prior`, which a previous run left at `path`'s final name: its rows
    /// whose authentication tags verify under that file's own run key, and backfill markers, both
    /// with INSERT OR IGNORE, so log-derived rows the replay will re-derive never overwrite what
    /// the log proves (a full recovery's reset deletes them; `[snapshots]` keeps them). Each
    /// imported row is re-tagged under this run's key, with the tag of the row below it as
    /// imported, so the prior run's versions of these rows no longer verify and no stale record
    /// of a predecessor's tag is carried over.
    /// Rows the host altered, or a run under another key wrote, fail verification and are dropped with a warning,
    /// never imported, and so is the backfill marker of each market that lost one, so a configured backfill seeds
    /// that market again. A prior file of another schema version is skipped: this build cannot
    /// authenticate its rows, and a configured backfill re-seeds the rest (a full recovery re-derives
    /// what the log proves). One transaction; the prior file is opened read-only and never modified.
    /// Error cases:
    /// - the prior file cannot be read
    pub fn import_prior(&mut self, prior: &Path) -> anyhow::Result<usize> {
        if !prior.exists() {
            return Ok(0);
        }
        // The prior file is derived and rebuildable: anything about it that cannot be read and
        // authenticated — a wrong schema, undecodable columns — makes it unavailable, not a boot
        // failure. The log re-derives what it proves, a configured backfill re-seeds the rest,
        // and activation replaces the file.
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
        // The markets any of whose prior rows was dropped: their backfill markers are not imported, so the backfill
        // seeds what was lost again. A key change drops every row, and with it every marker.
        let mut lost = std::collections::BTreeSet::new();
        {
            let mut insert = tx
                .prepare(
                    "INSERT OR IGNORE INTO marks (market, resolution, bucket, open, high, low, close, provenance, prev_bucket, tag, prev_tag)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                )
                .context("preparing the prior marks import")?;
            // The row last imported, whose new tag the next row of its pair records.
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
                // The row's link must name the row imported just below it; any other shape is a
                // gap, which the chain validation that follows the import refuses.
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
