//! This module reads pages of the marks cache, one bounded window for each request.
//!
//! Before the reader serves a page, it verifies each row's tag under the run key. It verifies each row's link against
//! the row below it. It also verifies the ends of the pair's chain against the committed chain anchors. A host that
//! deletes, reorders or rolls back the cache while the node runs is therefore rejected when the node serves a page.
//!
//! This module does not sign the pages. `api::signing` signs the answers that `api::marks` serves, and leaves an
//! answer unsigned in the cases that it describes.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, bail, ensure};
use engine_core::Fixed;
use engine_core::types::{MarketId, Millis};
use rusqlite::{OptionalExtension, params};
use tokio::sync::Semaphore;
use tokio::task::spawn_blocking;

use crate::history::marks::store::auth::Pins;
use crate::history::marks::store::chain::verify_row;
use crate::history::marks::store::{
    ChainAnchor, ChainAnchors, ChainHead, PageQuery, Row, SchemaRow, SnapRow, WINDOW, tag,
};
use crate::history::marks::{MarkEntry, MarksPage, Provenance, Resolution};
use crate::history::store::{self as store, read_only};

/// The query for the row just below a window. The window's first row must link to that row.
const BELOW: &str = "SELECT bucket, open, high, low, close, provenance, prev_bucket, tag, prev_tag FROM marks
    WHERE market = :market AND resolution = :resolution AND bucket < :from ORDER BY bucket DESC LIMIT 1";
/// The query for the row just above a window. When the page ends the window, that row's link must point to the page's
/// last row, or to the row below an empty window.
const ABOVE: &str = "SELECT bucket, open, high, low, close, provenance, prev_bucket, tag, prev_tag FROM marks
    WHERE market = :market AND resolution = :resolution AND bucket > :to ORDER BY bucket ASC LIMIT 1";

/// Reads pages of the cache, each on a new read-only connection.
#[derive(Clone)]
pub struct Reader {
    path: PathBuf,
    permits: Arc<Semaphore>,
    /// The authenticator that verifies each row's tag, under the same key that the writer derived the tag with.
    mac: hmac::Hmac<sha2::Sha256>,
    /// The schema that `SCHEMA` creates. Every read checks the file against it.
    schema: Arc<[SchemaRow]>,
    /// The committed chain anchors, shared with the writer. A page is served only against the head that the store
    /// advanced, so a rolled-back file fails before any entry leaves.
    anchors: Arc<Mutex<ChainAnchors>>,
    /// Whether the cache holds the history it serves. The cache's store sets the flag in `Store::catch_up`.
    ready: Arc<AtomicBool>,
}
impl Reader {
    /// Returns a reader of the cache at `path`, which authenticates rows with `mac` and checks chains against
    /// `anchors`. The reader uses its own read-only connections, while the store goes on writing for the task that
    /// owns it.
    pub(super) fn new(
        path: PathBuf,
        mac: hmac::Hmac<sha2::Sha256>,
        anchors: Arc<Mutex<ChainAnchors>>,
        ready: Arc<AtomicBool>,
    ) -> Self {
        Reader {
            path,
            permits: Arc::new(Semaphore::new(super::MAX_READS)),
            mac,
            schema: super::expected_schema().into(),
            anchors,
            ready,
        }
    }

    /// Returns whether the cache holds the history it serves. After a member's start, the cache serves nothing until
    /// its store has imported the member's earlier history, which happens when the catch-up succeeds.
    pub fn ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    /// Returns one page of `market`'s marks at `resolution`, oldest first, over the inclusive window [`from`, `to`].
    ///
    /// The page holds at most `limit` entries. The read fetches one more entry as a lookahead, which decides `next`.
    /// `max_limit` is the response cap that the page documents. Before anything is served, the reader verifies every
    /// row's tag and chain link, and checks the pair's chain head against the committed anchors. The page is read on a
    /// blocking thread that holds one of `MAX_READS` permits. The thread holds the permit until the read ends, even if
    /// the request is dropped.
    /// Error cases:
    /// - the cache cannot be opened or read
    /// - the cache holds another schema
    /// - the cache holds a row that does not parse
    /// - the cache's chain fails verification
    pub async fn page(
        &self,
        market: MarketId,
        resolution: Resolution,
        from: Millis,
        to: Millis,
        limit: usize,
        max_limit: usize,
    ) -> anyhow::Result<MarksPage> {
        let permit = self.permits.clone().acquire_owned().await.expect("the read semaphore is never closed");
        let (path, schema, mac, anchors) =
            (self.path.clone(), self.schema.clone(), self.mac.clone(), self.anchors.clone());
        let query = PageQuery { market, resolution, from, to, limit, max_limit };
        let read = spawn_blocking(move || {
            let _permit = permit;
            read_page(&path, &schema, &mac, &anchors, &query)
        });
        read.await.context("marks reader task")?
    }
}

/// The error for the stale-anchor race. In that race, a commit is published between one attempt's snapshot and its
/// read of the anchor, so the two belong to different commits. `read_page` re-synchronizes with a fresh snapshot and
/// anchor.
#[derive(Debug)]
pub(crate) struct StaleAnchor;

impl std::fmt::Display for StaleAnchor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the committed chain anchor and the snapshot come from different commits")
    }
}

impl std::error::Error for StaleAnchor {}

/// Reads one page from the cache at `path`, after checking that the cache holds exactly `schema`.
/// Error cases:
/// - the cache cannot be opened or read
/// - the cache holds another schema
/// - the cache holds a row that does not parse
/// - the cache's chain fails verification
pub(super) fn read_page(
    path: &Path,
    schema: &[SchemaRow],
    mac: &hmac::Hmac<sha2::Sha256>,
    anchors: &Arc<Mutex<ChainAnchors>>,
    query: &PageQuery,
) -> anyhow::Result<MarksPage> {
    read_page_with(path, schema, mac, anchors, query, &mut |_| {})
}

/// Reads one page in the same way as `read_page`, and calls `after_snapshot` with the attempt's number, counted from 0.
/// The call comes once the attempt holds its snapshot and before it reads the committed anchor. That interval is where
/// a racing commit lands, and a test fills it with a real commit.
/// Error cases:
/// - as for `read_page`
pub(super) fn read_page_with(
    path: &Path,
    schema: &[SchemaRow],
    mac: &hmac::Hmac<sha2::Sha256>,
    anchors: &Arc<Mutex<ChainAnchors>>,
    query: &PageQuery,
    after_snapshot: &mut dyn FnMut(usize),
) -> anyhow::Result<MarksPage> {
    // A commit publishes its anchors atomically. A mismatch can still mean that one commit landed between an attempt's
    // snapshot and its read of the anchor. The reader therefore re-synchronizes, twice if needed, with a fresh
    // snapshot and a fresh anchor each time, before it treats a mismatch as a rollback.
    for attempt in 0..2 {
        match read_page_once(path, schema, mac, anchors, query, true, &mut || after_snapshot(attempt)) {
            Err(e) if e.downcast_ref::<StaleAnchor>().is_some() => {}
            result => return result,
        }
    }
    read_page_once(path, schema, mac, anchors, query, false, &mut || after_snapshot(2))
}

/// Makes one attempt at `read_page`, on one snapshot of the file. `after_snapshot` runs once the snapshot is held.
/// With `allow_stale` set, an anchor and a snapshot from different commits report the stale-anchor race, so that the
/// caller can re-synchronize.
/// Error cases:
/// - the cache cannot be opened or read
/// - the cache holds another schema
/// - the cache holds a row that does not parse
/// - the cache's chain fails verification
/// - with `allow_stale` set, a raced commit reports the stale-anchor race
pub(crate) fn read_page_once(
    path: &Path,
    schema: &[SchemaRow],
    mac: &hmac::Hmac<sha2::Sha256>,
    anchors: &Arc<Mutex<ChainAnchors>>,
    query: &PageQuery,
    allow_stale: bool,
    after_snapshot: &mut dyn FnMut(),
) -> anyhow::Result<MarksPage> {
    let PageQuery { market, resolution, from, to, limit, max_limit } = *query;
    let mut conn = read_only(path)?;
    // The schema check and the page read see one snapshot of the file.
    let conn = conn.transaction().context("starting a marks read")?;
    store::check_schema(&conn, schema, path)?;
    after_snapshot();
    let (anchor, pins) = {
        let committed = anchors.lock().expect("the marks chain anchors are never poisoned");
        (committed.get(&(market, resolution)).copied(), committed.pins((market, resolution)))
    };
    // A row that the write path rewrote under a row above it is accepted only at its committed tag. An older authentic
    // version is a replay. On a snapshot older than the anchors, it can also be a raced commit.
    let pinned = |bucket: Millis, stored: &[u8; 16]| -> anyhow::Result<()> {
        if pins.get(&bucket).is_some_and(|committed| committed != stored) {
            if allow_stale {
                return Err(StaleAnchor.into());
            }
            bail!("a stored mark at {bucket} is an older version than the one committed for it");
        }
        Ok(())
    };
    let ends: Option<ChainAnchor> = conn
        .query_row(
            "SELECT
                 (SELECT bucket FROM marks WHERE market = :market AND resolution = :resolution ORDER BY bucket ASC LIMIT 1),
                 (SELECT tag FROM marks WHERE market = :market AND resolution = :resolution ORDER BY bucket ASC LIMIT 1),
                 (SELECT bucket FROM marks WHERE market = :market AND resolution = :resolution ORDER BY bucket DESC LIMIT 1),
                 (SELECT tag FROM marks WHERE market = :market AND resolution = :resolution ORDER BY bucket DESC LIMIT 1)",
            params![i64::from(market), resolution as i64],
            // The host can write any BLOB that the loose schema accepts. A malformed tag therefore fails the read like
            // any other corruption, and it never panics the node.
            |row| {
                let floor: Option<(Millis, [u8; 16])> = row.get::<_, Option<Millis>>(0)?.zip(row.get(1)?);
                let head: Option<(Millis, [u8; 16])> = row.get::<_, Option<Millis>>(2)?.zip(row.get(3)?);
                Ok(floor.zip(head).map(|(floor, head)| ChainAnchor {
                    floor: ChainHead { bucket: floor.0, tag: floor.1 },
                    head: ChainHead { bucket: head.0, tag: head.1 },
                }))
            },
        )
        .context("reading the marks chain ends")?;
    match (anchor, ends) {
        (Some(anchor), Some(ends)) => {
            // A commit publishes its anchors atomically. A race and a rollback can both leave the file and the anchor
            // in different states, so re-synchronize before treating a mismatch as a rollback.
            if anchor != ends && allow_stale {
                return Err(StaleAnchor.into());
            }
            ensure!(
                anchor == ends,
                "the {market} {resolution:?} marks were rolled back: the file's chain floor or head does not match the committed anchor"
            );
        }
        // Creating and removing a pair also publish atomically with a commit. As with a mismatch, these shapes are
        // reported as a stale anchor on an attempt that tolerates staleness, and rejected on the last attempt.
        (Some(_), None) if allow_stale => return Err(StaleAnchor.into()),
        (None, Some(_)) if allow_stale => return Err(StaleAnchor.into()),
        (Some(_), None) => {
            bail!("the {market} {resolution:?} marks lost every bucket below the committed chain anchor")
        }
        (None, Some(_)) => {
            bail!("the {market} {resolution:?} cache holds rows no committed chain anchor names")
        }
        (None, None) => {}
    }
    let below: Option<SnapRow> = conn
        .query_row(BELOW, params![i64::from(market), resolution as i64, from], |row| SnapRow::from_row(row, 0))
        .optional()
        .context("reading below the marks window")?;
    if let Some(below) = &below {
        verify_row(mac, market, resolution, below).context("reading below the marks window")?;
        pinned(below.bucket, &below.tag)?;
    }
    let above: Option<SnapRow> = conn
        .query_row(ABOVE, params![i64::from(market), resolution as i64, to], |row| SnapRow::from_row(row, 0))
        .optional()
        .context("reading above the marks window")?;
    if let Some(above) = &above {
        verify_row(mac, market, resolution, above).context("reading above the marks window")?;
        pinned(above.bucket, &above.tag)?;
    }
    // Fetch one more row than the page holds, to learn whether a newer page follows.
    let fetched = i64::try_from(limit).context("page limit")?.saturating_add(1);
    let mut stmt = conn.prepare(WINDOW).context("preparing a marks page")?;
    let rows = stmt
        .query_map(params![i64::from(market), resolution as i64, from, to, fetched], |row| {
            Ok((
                row.get::<_, Millis>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, Option<Millis>>(6)?,
                row.get::<_, [u8; 16]>(7)?,
                row.get::<_, Option<[u8; 16]>>(8)?,
            ))
        })
        .context("reading a marks page")?;
    let mut previous = below.as_ref().map(|below| (below.bucket, below.tag));
    let mut entries: Vec<MarkEntry> = rows
        .map(|row| {
            let (ts, open, high, low, close, provenance, prev, stored, prev_tag) =
                row.context("reading a marks row")?;
            // A row the host rewrote fails authentication before it can be served.
            let expected = tag(
                mac,
                market,
                resolution,
                ts,
                &Row { open: &open, high: &high, low: &low, close: &close, provenance: &provenance, prev, prev_tag },
            );
            ensure!(stored == expected, "a stored mark at {ts} fails authentication");
            pinned(ts, &stored)?;
            // The chain link must point to the bucket actually below the row. A deletion or a reorder therefore breaks
            // the page that spans it, and a floor row links to nothing.
            ensure!(
                prev == previous.map(|below| below.0),
                "a stored mark at {ts} breaks the chain: its link does not name the bucket below it"
            );
            ensure!(
                binds(&pins, previous, prev_tag),
                "a stored mark at {ts} breaks the chain: its link is bound to another version of the bucket below it"
            );
            previous = Some((ts, stored));
            let parse = |text: String| text.parse::<Fixed>().with_context(|| format!("a stored mark {text:?}"));
            Ok(MarkEntry {
                ts,
                open: parse(open)?,
                high: parse(high)?,
                low: parse(low)?,
                close: parse(close)?,
                provenance: Provenance::parse(&provenance)
                    .with_context(|| format!("a stored provenance {provenance:?}"))?,
            })
        })
        .collect::<anyhow::Result<_>>()?;
    let next = if entries.len() > limit {
        entries.truncate(limit);
        entries.last().map(|entry| entry.ts + 1)
    } else {
        None
    };
    // The successor above the window closes the span that this read vouches for. Its link must point to the window's
    // last row, or to the row below an empty window, so the same read rejects a deletion just above `to`. A truncated
    // page already verified its lookahead row in the loop above. The rows that it did not fetch are for the next page
    // to vouch for, so the row above `to` may point to one of them.
    if next.is_none()
        && let Some(above) = &above
    {
        ensure!(
            above.prev == previous.map(|below| below.0),
            "a stored mark at {} breaks the chain: its link does not name the bucket below it",
            above.bucket
        );
        ensure!(
            binds(&pins, previous, above.prev_tag),
            "a stored mark at {} breaks the chain: its link is bound to another version of the bucket below it",
            above.bucket
        );
    }
    Ok(MarksPage { market, resolution: resolution.as_str(), entries, next, max_limit })
}

/// Returns whether the tag a row recorded for the row below it is the tag that the row below carries at present. A
/// row that the write path rewrote under a row above it is pinned instead, at its committed tag. The row above then
/// still holds the tag it recorded earlier. The floor records nothing.
fn binds(pins: &Pins, below: Option<(Millis, [u8; 16])>, recorded: Option<[u8; 16]>) -> bool {
    match below {
        None => recorded.is_none(),
        Some((bucket, tag)) => pins.contains_key(&bucket) || recorded == Some(tag),
    }
}
