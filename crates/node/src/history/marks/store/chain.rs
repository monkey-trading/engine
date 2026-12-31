//! This module maintains the chained index over the marks cache.
//!
//! A pair is one market at one resolution, and its rows form one chain. Each row stores a link, `prev_bucket`, that
//! points to the bucket below it. The link is NULL for the chain's lowest row, its floor. The chain's highest row is
//! its head. Every row's tag binds its link. A host that deletes, reorders or rolls back rows therefore breaks the
//! chain, and the next read that iterates over the chain detects the break.
//!
//! The writer maintains this invariant inside each transaction. It validates the committed floor and head of each
//! pair before it touches the pair. It re-links rows only over what the transaction itself deleted or inserted. A
//! chain that does not match its committed anchor shows host tampering. So does a predecessor link that the
//! writer did not move. Reads must keep seeing such tampering, so the writer never heals it.
//!
//! This module does not merge log marks into buckets. `merge` does that on the live write path.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, bail, ensure};
use engine_core::types::{MarketId, Millis};
use rusqlite::{Connection, OptionalExtension, Transaction, named_params, params};

use crate::history::marks::Resolution;
use crate::history::marks::store::auth::{PairCommit, Pins, Rewrites, Row, tag};
use crate::history::marks::store::merge;
use crate::history::marks::store::{ChainAnchor, ChainAnchors, ChainHead, Seed, SnapRow};
use crate::history::marks::{Provenance, Retentions};

/// Checks that a stored row carries its tag, an HMAC of every stored field, including the chain link. A row that the
/// host rewrote therefore fails verification before it can be served, merged or re-linked.
/// Error cases:
/// - the tag does not match the stored fields
pub(crate) fn verify_row(
    mac: &hmac::Hmac<sha2::Sha256>,
    market: MarketId,
    resolution: Resolution,
    row: &SnapRow,
) -> anyhow::Result<()> {
    let expected = tag(mac, market, resolution, row.bucket, &row.fields());
    ensure!(row.tag == expected, "the {market} {resolution:?} bucket at {} fails authentication", row.bucket);
    Ok(())
}

/// The statement that `retag` runs. A caller that re-tags many rows prepares it once.
pub(crate) const RETAG: &str = "UPDATE marks SET prev_bucket = ?4, tag = ?5, prev_tag = ?6
     WHERE market = ?1 AND resolution = ?2 AND bucket = ?3";

/// Re-links `row` to `below` and leaves the row's content unchanged. `below` is the bucket below the row, with the tag
/// that the bucket's row carries. The function updates the chain link and the tag that binds it, through `update`. The
/// caller prepares `update` from `RETAG`, in the transaction that reads the chain. Returns the row's new tag.
/// Error cases:
/// - the update fails
pub(crate) fn retag_with(
    update: &mut rusqlite::Statement<'_>,
    mac: &hmac::Hmac<sha2::Sha256>,
    market: MarketId,
    resolution: Resolution,
    row: &SnapRow,
    below: Option<(Millis, [u8; 16])>,
) -> anyhow::Result<[u8; 16]> {
    let (prev, prev_tag) = (below.map(|below| below.0), below.map(|below| below.1));
    let fields = Row { prev, prev_tag, ..row.fields() };
    let tag = tag(mac, market, resolution, row.bucket, &fields);
    update
        .execute(params![i64::from(market), resolution as i64, row.bucket, prev, tag, prev_tag])
        .with_context(|| format!("re-linking the {market} {resolution:?} bucket at {}", row.bucket))?;
    Ok(tag)
}

/// Runs `retag_with` for a single row.
/// Error cases:
/// - the update fails
pub(crate) fn retag(
    mac: &hmac::Hmac<sha2::Sha256>,
    tx: &rusqlite::Transaction,
    market: MarketId,
    resolution: Resolution,
    row: &SnapRow,
    below: Option<(Millis, [u8; 16])>,
) -> anyhow::Result<[u8; 16]> {
    let mut update = tx.prepare(RETAG).context("preparing a marks re-link")?;
    retag_with(&mut update, mac, market, resolution, row, below)
}

/// Checks that the stored row at `bucket`, with `tag`, is the version this node last wrote for it. A write calls this
/// function before it builds on the row, re-tags it, or binds its tag into a new row.
///
/// The host can put an older authentic version of a row back. A write that kept that content under a new tag would
/// bless it. The rules depend on the row:
///
/// - A row that this transaction rewrote, listed in `written`, is current by construction.
/// - A pinned row must carry its pin.
/// - Any other row with a row above it must carry the tag that the row above recorded. The row above must itself
///   authenticate. The row above must also carry its pin, unless this transaction rewrote the row above.
/// - A row with nothing above it is the head, which the committed head anchor already checked.
///
/// Error cases:
/// - the row is not the pinned version
/// - the row is not the one that the authentic row above it recorded
/// - the row above it cannot be read
/// - the row above it fails authentication
/// - the row above it is not the version committed for it
/// - the row above it does not link to the row
pub(crate) fn ensure_current(
    mac: &hmac::Hmac<sha2::Sha256>,
    tx: &Transaction,
    pins: Option<&Pins>,
    written: Option<&BTreeSet<Millis>>,
    (market, resolution): (MarketId, Resolution),
    bucket: Millis,
    tag: [u8; 16],
) -> anyhow::Result<()> {
    if written.is_some_and(|written| written.contains(&bucket)) {
        return Ok(());
    }
    if let Some(pinned) = pins.and_then(|pins| pins.get(&bucket)) {
        ensure!(*pinned == tag, "the {market} {resolution:?} bucket at {bucket} is not the version committed for it");
        return Ok(());
    }
    let above: Option<SnapRow> = tx
        .query_row(
            SUCCESSOR,
            named_params! {":market": i64::from(market), ":resolution": resolution as i64, ":bucket": bucket},
            |row| SnapRow::from_row(row, 0),
        )
        .optional()
        .with_context(|| format!("reading the {market} {resolution:?} chain above {bucket}"))?;
    let Some(above) = above else { return Ok(()) };
    // The recorded tag is only as good as the row that holds it. A forged row above fails here, and a stale one fails
    // its own pin.
    verify_row(mac, market, resolution, &above)?;
    let rewritten = written.is_some_and(|written| written.contains(&above.bucket));
    if let Some(pinned) = pins.and_then(|pins| pins.get(&above.bucket)).filter(|_| !rewritten) {
        ensure!(
            *pinned == above.tag,
            "the {market} {resolution:?} bucket at {} is not the version committed for it",
            above.bucket
        );
    }
    ensure!(
        above.prev == Some(bucket),
        "the {market} {resolution:?} chain is broken at {}: its link does not name the bucket below it",
        above.bucket
    );
    ensure!(
        above.prev_tag == Some(tag),
        "the {market} {resolution:?} bucket at {bucket} is not the version the row above it recorded"
    );
    Ok(())
}

/// Records that `bucket` was rewritten in place, so that `anchor_updates` pins its tag.
pub(crate) fn rewrote(rewrites: &mut Rewrites, market: MarketId, resolution: Resolution, bucket: Millis) {
    rewrites.entry((market, resolution)).or_default().insert(bucket);
}

/// The query for one stored row of one pair. The merge reads the bucket that a sample lands in with this query.
pub(crate) const ROW_AT: &str =
    "SELECT bucket, open, high, low, close, provenance, prev_bucket, tag, prev_tag FROM marks
    WHERE market = :market AND resolution = :resolution AND bucket = :bucket";
/// The query for the greatest bucket below `bucket`, with its tag. A stored or new row at `bucket` must link to that
/// bucket, and a new row binds that tag.
pub(crate) const PREDECESSOR: &str = "SELECT bucket, tag FROM marks
    WHERE market = :market AND resolution = :resolution AND bucket < :bucket ORDER BY bucket DESC LIMIT 1";
/// The query for the least row above `bucket`. A fresh insert can leave that row's link stale. The link may change
/// only from the floor's NULL or across a gap that the insert fills, and only to point to the insert itself.
pub(crate) const SUCCESSOR: &str =
    "SELECT bucket, open, high, low, close, provenance, prev_bucket, tag, prev_tag FROM marks
    WHERE market = :market AND resolution = :resolution AND bucket > :bucket ORDER BY bucket ASC LIMIT 1";
/// The query for whether a bucket holds a row.
pub(crate) const EXISTS: &str =
    "SELECT EXISTS(SELECT 1 FROM marks WHERE market = :market AND resolution = :resolution AND bucket = :bucket)";
/// The query for one pair's whole floor row. A prune checks that row against the last bucket it deleted.
const FLOOR_ROW: &str = "SELECT bucket, open, high, low, close, provenance, prev_bucket, tag, prev_tag FROM marks
    WHERE market = ?1 AND resolution = ?2 ORDER BY bucket ASC LIMIT 1";
/// The query for one pair's floor bucket and tag, half of the pair's committed anchor.
const FLOOR: &str = "SELECT bucket, tag FROM marks
    WHERE market = :market AND resolution = :resolution ORDER BY bucket ASC LIMIT 1";
/// The query for one pair's head bucket and tag, the other half of the pair's committed anchor.
const HEAD: &str = "SELECT bucket, tag FROM marks
    WHERE market = :market AND resolution = :resolution ORDER BY bucket DESC LIMIT 1";

/// The updates that one write publishes with its commit. `Some` holds a pair's newly committed floor and head and the
/// rows that the write rewrote. `None` marks a pair whose every bucket the write removed.
pub(crate) type ChainUpdates = BTreeMap<(MarketId, Resolution), Option<PairCommit>>;

/// One pair's planned deletion, which holds the pair's horizon and the rows below it, in bucket order. The horizon is
/// `newest` less the resolution's retention, and the rows below it expire. Here `newest` is the time in milliseconds
/// that `plan_prune` counts back from.
struct PairPrune {
    market: MarketId,
    resolution: Resolution,
    horizon: Millis,
    rows: Vec<SnapRow>,
}

/// The buckets that one prune will delete, by pair. The plan is made after the write's own merges or inserts, and
/// before the prune deletes anything.
pub(crate) struct PrunePlan {
    pairs: Vec<PairPrune>,
}

/// The query for the rows of one pair below its horizon, which is a primary-key prefix search.
pub(crate) const EXPIRING: &str =
    "SELECT bucket, open, high, low, close, provenance, prev_bucket, tag, prev_tag FROM marks
    WHERE market = :market AND resolution = :resolution AND bucket < :horizon ORDER BY bucket";
/// The statement that deletes the rows `EXPIRING` plans, over the same primary-key prefix.
pub(crate) const DELETE_EXPIRED: &str =
    "DELETE FROM marks WHERE market = :market AND resolution = :resolution AND bucket < :horizon";

/// Returns the floor and head of one pair, as the file holds them when called. Returns `None` when the pair
/// has no rows.
/// Error cases:
/// - the floor or head cannot be read
pub(crate) fn pair_anchor(
    conn: &Connection,
    market: MarketId,
    resolution: Resolution,
) -> anyhow::Result<Option<ChainAnchor>> {
    let floor: Option<(Millis, [u8; 16])> = conn
        .query_row(FLOOR, params![i64::from(market), resolution as i64], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()
        .with_context(|| format!("reading the {market} {resolution:?} chain floor"))?;
    let Some((floor_bucket, floor_tag)) = floor else { return Ok(None) };
    let (head_bucket, head_tag): (Millis, [u8; 16]) = conn
        .query_row(HEAD, params![i64::from(market), resolution as i64], |row| Ok((row.get(0)?, row.get(1)?)))
        .with_context(|| format!("reading the {market} {resolution:?} chain head"))?;
    Ok(Some(ChainAnchor {
        floor: ChainHead { bucket: floor_bucket, tag: floor_tag },
        head: ChainHead { bucket: head_bucket, tag: head_tag },
    }))
}

/// Checks that every touched pair's floor and head equal its committed anchor. The write is about to build on these
/// chains. A file that does not match what this node committed is therefore rejected before anything changes, and
/// it is never adopted.
/// Error cases:
/// - a pair's floor or head cannot be read
/// - a pair's floor or head does not match its committed anchor
pub(crate) fn check_anchors(
    tx: &Transaction,
    prior: &ChainAnchors,
    pairs: &BTreeSet<(MarketId, Resolution)>,
) -> anyhow::Result<()> {
    for (market, resolution) in pairs {
        let current = pair_anchor(tx, *market, *resolution)?;
        ensure!(
            current == prior.get(&(*market, *resolution)).copied(),
            "the {market} {resolution:?} chain no longer matches its committed anchor: its floor or head changed outside a write"
        );
    }
    Ok(())
}

/// Derives the updates for the touched pairs from the transaction's own view after the write. The committed anchors
/// therefore describe exactly what the transaction wrote, and never unvalidated disk contents. Every bucket that the
/// write rewrote and that survives is pinned at its tag. `rebound` marks a write that re-bound every row of the pairs,
/// so that no earlier pin survives.
/// Error cases:
/// - a pair's floor, head, or rewritten row cannot be read
pub(crate) fn anchor_updates(
    tx: &Transaction,
    pairs: &BTreeSet<(MarketId, Resolution)>,
    rewrites: &Rewrites,
    rebound: bool,
) -> anyhow::Result<ChainUpdates> {
    let mut updates = ChainUpdates::new();
    for &(market, resolution) in pairs {
        let Some(anchor) = pair_anchor(tx, market, resolution)? else {
            updates.insert((market, resolution), None);
            continue;
        };
        let mut rewritten = Pins::new();
        for &bucket in rewrites.get(&(market, resolution)).into_iter().flatten() {
            let tag: Option<[u8; 16]> = tx
                .query_row(
                    "SELECT tag FROM marks WHERE market = ?1 AND resolution = ?2 AND bucket = ?3",
                    params![i64::from(market), resolution as i64, bucket],
                    |row| row.get(0),
                )
                .optional()
                .with_context(|| format!("reading the rewritten {market} {resolution:?} bucket at {bucket}"))?;
            rewritten.extend(tag.map(|tag| (bucket, tag)));
        }
        updates.insert((market, resolution), Some(PairCommit { anchor, rewritten, rebound }));
    }
    Ok(updates)
}

/// Returns the pairs whose committed floor lies below their resolution's horizon, counted back from `newest`. A
/// write examines for pruning only these pairs and the pairs that it writes. The function reads the anchors, so it
/// costs no query.
pub(crate) fn expiring_pairs(
    prior: &ChainAnchors,
    retentions: &Retentions,
    newest: Millis,
) -> BTreeSet<(MarketId, Resolution)> {
    prior
        .iter()
        .filter(|((_, resolution), anchor)| {
            retentions
                .of_resolution(*resolution)
                .is_some_and(|retention| anchor.floor.bucket < newest.saturating_sub(retention))
        })
        .map(|(pair, _)| *pair)
        .collect()
}

/// Plans the buckets that `pairs` will prune, counted back from `newest`. The plan decides which rows are deleted.
///
/// `pairs` must hold every pair the write touched and every pair that `expiring_pairs` returned. A pair outside
/// `pairs` is not examined. Planning only reads, and `apply_prune` does the deleting.
/// Error cases:
/// - the plan cannot be read
pub(crate) fn plan_prune(
    tx: &Transaction,
    retentions: &Retentions,
    newest: Millis,
    pairs: &BTreeSet<(MarketId, Resolution)>,
) -> anyhow::Result<PrunePlan> {
    let mut stmt = tx.prepare(EXPIRING).context("planning the prune")?;
    let mut planned = Vec::new();
    for &(market, resolution) in pairs {
        let Some(retention) = retentions.of_resolution(resolution) else { continue };
        let horizon = newest.saturating_sub(retention);
        let rows = stmt
            .query_map(
                named_params! {":market": i64::from(market), ":resolution": resolution as i64, ":horizon": horizon},
                |row| SnapRow::from_row(row, 0),
            )
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
            .with_context(|| format!("planning the {market} {resolution:?} prune"))?;
        if !rows.is_empty() {
            planned.push(PairPrune { market, resolution, horizon, rows });
        }
    }
    Ok(PrunePlan { pairs: planned })
}

/// Deletes the planned buckets, and sets a new floor for each pair that keeps rows after the delete.
///
/// The expiring rows are a prefix of the pair's chain, and the delete removes them and every link to them. Each
/// expiring row must therefore authenticate and point to the row actually below it. Otherwise the delete would erase
/// the last record of a host deletion, including a record that the host edited into a row that fails verification.
/// A surviving floor's link may be cleared only when it points to the last bucket that this delete removed. A link that
/// points to any other missing bucket shows a host deletion, which this write rejects and never heals.
/// Error cases:
/// - the delete fails
/// - an expiring or floor row fails authentication
/// - a link points to a bucket that is already missing
/// - the floor row cannot be read
/// - the floor row's re-tag fails
/// - a floor has no link
/// - a floor link points to a bucket other than the last one this prune deleted
/// - the floor is not the version last written for it, as `ensure_current` lists
pub(crate) fn apply_prune(
    mac: &hmac::Hmac<sha2::Sha256>,
    tx: &Transaction,
    plan: &PrunePlan,
    rewrites: &mut Rewrites,
    prior: &ChainAnchors,
) -> anyhow::Result<()> {
    for PairPrune { market, resolution, horizon, rows } in &plan.pairs {
        let (market, resolution) = (*market, *resolution);
        let mut previous = None;
        for row in rows {
            // Authenticate the row before trusting its link. An edited row fails here, and is never healed.
            verify_row(mac, market, resolution, row)?;
            ensure!(
                row.prev == previous,
                "the {market} {resolution:?} chain is broken at {}: its link names a bucket that is already missing",
                row.bucket
            );
            previous = Some(row.bucket);
        }
        let last = previous.expect("a planned pair has rows");
        tx.execute(
            DELETE_EXPIRED,
            named_params! {":market": i64::from(market), ":resolution": resolution as i64, ":horizon": horizon},
        )
        .with_context(|| format!("pruning {market} {resolution:?} marks"))?;
        // A pair that had rows below the horizon and keeps rows must have a floor whose link points to the last deleted
        // bucket. Every other surviving row's predecessor is at or above the horizon and still present. A NULL link,
        // or a link that skips that bucket, shows a restored snapshot row. The write rejects that row rather than
        // publish it as the new floor.
        let floor: Option<SnapRow> = tx
            .query_row(FLOOR_ROW, params![i64::from(market), resolution as i64], |row| SnapRow::from_row(row, 0))
            .optional()
            .with_context(|| format!("reading the pruned {resolution:?} floor of {market}"))?;
        let Some(floor) = floor else { continue };
        verify_row(mac, market, resolution, &floor)?;
        let Some(prev) = floor.prev else {
            bail!(
                "the {market} {resolution:?} chain is broken at {}: its floor names nothing, below buckets this prune deleted",
                floor.bucket
            );
        };
        ensure!(
            prev == last,
            "the {market} {resolution:?} chain is broken at {}: its floor names the bucket {prev}, not the last this prune deleted",
            floor.bucket
        );
        let pair = (market, resolution);
        let pins = prior.pins(pair);
        ensure_current(mac, tx, Some(pins.as_ref()), rewrites.get(&pair), pair, floor.bucket, floor.tag)?;
        retag(mac, tx, market, resolution, &floor, None)?;
        rewrote(rewrites, market, resolution, floor.bucket);
    }
    Ok(())
}

/// Seeds `rows`, provider candles converted into buckets, and adds only the buckets that the cache does not already
/// hold. Seeded history never overwrites the prices of log-derived marks or of an earlier seed. Returns how many rows
/// were added, with the existing buckets whose links the seed rewrote.
///
/// Inserts run oldest first, and each insert links to the bucket actually below it. Only the existing row above an
/// insert can need re-linking. That row is re-linked to the insert itself, never over a bucket that vanished some
/// other way. `prior` holds the pins that an insert's predecessor and successor are checked against.
/// Error cases:
/// - the transaction fails
/// - a stored row fails authentication
/// - a successor row cannot be re-linked, as `relink_successor` lists
/// - a row that the write builds on is not the version last written for that row
pub(crate) fn seed(
    mac: &hmac::Hmac<sha2::Sha256>,
    tx: &Transaction,
    rows: &[Seed],
    prior: &ChainAnchors,
) -> anyhow::Result<(usize, Rewrites)> {
    let mut by_pair: BTreeMap<(MarketId, Resolution), Vec<&Seed>> = BTreeMap::new();
    for row in rows {
        by_pair.entry((row.market, row.resolution)).or_default().push(row);
    }
    let mut inserted = 0;
    let pairs: BTreeSet<_> = by_pair.keys().copied().collect();
    let mut stmts = merge::MergeStmts::prepare(tx, prior, &pairs)?;
    for ((market, resolution), mut seeds) in by_pair {
        seeds.sort_by_key(|seed| seed.ts);
        let mut fresh: BTreeSet<Millis> = BTreeSet::new();
        for seed in seeds {
            if fresh.contains(&seed.ts) {
                continue;
            }
            let exists: i64 = tx
                .query_row(EXISTS, params![i64::from(market), resolution as i64, seed.ts], |row| row.get(0))
                .with_context(|| format!("reading the {market} {resolution:?} chain at {}", seed.ts))?;
            if exists == 1 {
                continue;
            }
            let pred = stmts.predecessor(market, resolution, seed.ts)?;
            // The new row binds its predecessor's tag, so reject a predecessor that is a restored older version.
            if let Some((below, below_tag)) = pred.filter(|(below, _)| !fresh.contains(below)) {
                stmts.ensure_current(mac, tx, market, resolution, below, below_tag)?;
            }
            let provenance = Provenance::SeededFromProvider.as_str();
            let (open, high, low, close) =
                (seed.open.to_string(), seed.high.to_string(), seed.low.to_string(), seed.close.to_string());
            let tag = tag(
                mac,
                market,
                resolution,
                seed.ts,
                &Row {
                    open: &open,
                    high: &high,
                    low: &low,
                    close: &close,
                    provenance,
                    prev: pred.map(|pred| pred.0),
                    prev_tag: pred.map(|pred| pred.1),
                },
            );
            inserted += tx
                .execute(
                    "INSERT INTO marks (market, resolution, bucket, open, high, low, close, provenance, prev_bucket, tag, prev_tag)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        i64::from(market),
                        resolution as i64,
                        seed.ts,
                        open,
                        high,
                        low,
                        close,
                        provenance,
                        pred.map(|pred| pred.0),
                        tag,
                        pred.map(|pred| pred.1)
                    ],
                )
                .with_context(|| format!("seeding {market} {resolution:?} at {}", seed.ts))?;
            fresh.insert(seed.ts);
        }
        // Only the existing row directly above an insert can have a stale link. The rows that this seed inserted
        // chained to each other as they went in.
        for bucket in fresh.iter().copied() {
            merge::relink_successor(mac, tx, &mut stmts, market, resolution, bucket, &fresh)?;
        }
    }
    Ok((inserted, stmts.into_rewrites()))
}
