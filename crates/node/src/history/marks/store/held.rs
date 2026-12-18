//! What a cache holds of a market, which a backfill reads to fetch only what the cache lacks.

use std::path::Path;

use anyhow::Context;
use engine_core::types::{MarketId, Millis};
use rusqlite::{Connection, params};

use crate::history::marks::Resolution;
use crate::history::marks::backfill::{Held, Span};
use crate::history::marks::store::{Store, read_only};

/// The resolutions a provider backfill seeds.
const BACKFILLED: [Resolution; 3] = [Resolution::M1, Resolution::H1, Resolution::D1];

impl Store {
    /// The oldest and newest bucket this cache holds of `market` at each backfilled resolution, of any provenance.
    /// Error cases:
    /// - the buckets cannot be read
    pub(crate) fn held(&self, market: MarketId) -> anyhow::Result<Held> {
        held(&self.conn, market)
    }
}

/// What the cache file at `path` holds of `market`, as `Store::held` reads it but without the cache's key, so a
/// member that follows can plan its fetch from the cache an earlier turn left. No row is verified: the answer is a
/// hint, and a host that alters the file can only make the member fetch more or less provider history than it
/// lacks: the rows it fetches are tagged under the key when the node starts, and the log-derived marks come from the
/// log. A file that is missing or does not read holds nothing.
pub(crate) fn held_in_file(path: &Path, market: MarketId) -> Held {
    let read = || -> anyhow::Result<Held> { held(&read_only(path)?, market) };
    if !path.exists() {
        return Held::new();
    }
    read().unwrap_or_else(|e| {
        tracing::debug!(market, path = %path.display(), "the marks cache's span is not read, so the market is fetched whole: {e:#}");
        Held::new()
    })
}

fn held(conn: &Connection, market: MarketId) -> anyhow::Result<Held> {
    let mut held = Held::new();
    for resolution in BACKFILLED {
        let (oldest, newest): (Option<Millis>, Option<Millis>) = conn
            .query_row(
                "SELECT MIN(bucket), MAX(bucket) FROM marks WHERE market = ?1 AND resolution = ?2",
                params![i64::from(market), resolution as i64],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .with_context(|| format!("reading the {market} {resolution:?} buckets held"))?;
        if let Some((oldest, newest)) = oldest.zip(newest) {
            held.insert(resolution, Span { oldest, newest });
        }
    }
    Ok(held)
}
