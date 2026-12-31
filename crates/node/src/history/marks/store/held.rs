//! This module reports what a cache holds of a market. A backfill reads that report to fetch only what the cache
//! lacks.
//!
//! This module does not decide what to fetch. `marks::backfill::gaps` plans that from this report.

use std::path::Path;

use anyhow::Context;
use engine_core::types::{MarketId, Millis};
use rusqlite::{Connection, params};
use tracing::debug;

use crate::history::marks::Resolution;
use crate::history::marks::backfill::{Held, Span};
use crate::history::marks::store::{SCHEMA_VERSION, Store, read_only};

/// The resolutions a provider backfill seeds.
const BACKFILLED: [Resolution; 3] = [Resolution::M1, Resolution::H1, Resolution::D1];

impl Store {
    /// Returns the oldest and newest bucket that this cache holds of `market` at each backfilled resolution, of any
    /// provenance.
    /// Error cases:
    /// - the buckets cannot be read
    pub(crate) fn held(&self, market: MarketId) -> anyhow::Result<Held> {
        held(&self.conn, market)
    }
}

/// Returns what the cache file at `path` holds of `market`, as `Store::held` reads it, but without the cache's key. A
/// member that follows can therefore plan its fetch from the cache that an earlier turn left.
///
/// No row is verified, because the answer is only a hint. A host that alters the file can only make the member fetch
/// more or less provider history than it lacks, and the start's backfill then makes up the difference. The function
/// returns an empty result for a file that is missing, does not read, or holds another schema version than this
/// release's. The start does not import such a file.
pub(crate) fn held_in_file(path: &Path, market: MarketId) -> Held {
    let read = || -> anyhow::Result<Held> {
        let conn = read_only(path)?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        anyhow::ensure!(version == SCHEMA_VERSION, "the cache holds schema {version}, not {SCHEMA_VERSION}");
        held(&conn, market)
    };
    if !path.exists() {
        return Held::new();
    }
    read().unwrap_or_else(|e| {
        debug!(market, path = %path.display(), "the marks cache's span is not read, so the market is fetched whole: {e:#}");
        Held::new()
    })
}

/// Returns, for each backfilled resolution of `market` in `conn`, the oldest and newest bucket and whether any bucket
/// came from a provider.
/// Error cases:
/// - a bucket read fails
fn held(conn: &Connection, market: MarketId) -> anyhow::Result<Held> {
    let mut held = Held::new();
    for resolution in BACKFILLED {
        let (oldest, newest, seeded): (Option<Millis>, Option<Millis>, Option<bool>) = conn
            .query_row(
                "SELECT MIN(bucket), MAX(bucket), MAX(provenance = 'seeded_from_provider') FROM marks
                 WHERE market = ?1 AND resolution = ?2",
                params![i64::from(market), resolution as i64],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .with_context(|| format!("reading the {market} {resolution:?} buckets held"))?;
        if let Some((oldest, newest)) = oldest.zip(newest) {
            held.insert(resolution, Span { oldest, newest, seeded: seeded.unwrap_or(false) });
        }
    }
    Ok(held)
}
