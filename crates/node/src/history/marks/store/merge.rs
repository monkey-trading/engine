//! This module merges a log mark into its bucket, which is the live write path.
//!
//! A fresh bucket receives a chain link that points to the bucket below it. It also repairs the link of the row above
//! it, where that link was the floor's NULL or crossed the gap that the bucket fills. A row that the host altered
//! fails the write, which then changes nothing. The host may have altered the row's prices, its provenance, a value
//! so that it does not parse, or its chain link.
//!
//! This module does not seed provider history or prune old buckets. `chain` does both.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use anyhow::{Context, ensure};
use rusqlite::{OptionalExtension, Statement, Transaction, params};

use engine_core::Fixed;
use engine_core::types::{MarketId, Millis};

use crate::history::marks::Provenance;
use crate::history::marks::Resolution;
use crate::history::marks::store::ChainAnchors;
use crate::history::marks::store::SnapRow;
use crate::history::marks::store::auth::{Pins, Rewrites, Row, tag};
use crate::history::marks::store::chain::{PREDECESSOR, ROW_AT, SUCCESSOR, ensure_current, retag, rewrote, verify_row};

/// The statement that stores the row a merge writes. Nothing else shares it, so the statement belongs to the merge
/// alone.
const INSERT: &str =
    "INSERT OR REPLACE INTO marks (market, resolution, bucket, open, high, low, close, provenance, prev_bucket, tag, prev_tag)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)";

/// The statements that one write prepares once and every sample's merge reuses, with what the write rewrote in place.
///
/// The statements read the row that a sample lands in, the chain link below it and the row above a fresh bucket, and
/// they store the row. The struct also holds each pair's pins as the write found them, and each pair's head, which
/// rises when a merge lands a bucket above it. A merge into a lower bucket is thereby known to sit under a row. The
/// struct also holds the buckets that the write rewrote. The struct is dropped before the write commits.
pub(crate) struct MergeStmts<'tx> {
    row_at: Statement<'tx>,
    predecessor: Statement<'tx>,
    insert: Statement<'tx>,
    successor: Statement<'tx>,
    pairs: BTreeMap<(MarketId, Resolution), PairState>,
    rewrites: Rewrites,
}

/// A pair in a write, with the bucket of its head so far in the write and the rows pinned in it as the write found
/// them.
struct PairState {
    head: Millis,
    pins: Arc<Pins>,
}

impl<'tx> MergeStmts<'tx> {
    /// Prepares the four statements on `tx`, for `pairs` as `prior` committed them.
    /// Error cases:
    /// - a statement does not prepare
    pub(crate) fn prepare(
        tx: &'tx Transaction,
        prior: &ChainAnchors,
        pairs: &BTreeSet<(MarketId, Resolution)>,
    ) -> anyhow::Result<Self> {
        let prepare = |sql| tx.prepare(sql).context("preparing a marks merge");
        Ok(Self {
            row_at: prepare(ROW_AT)?,
            predecessor: prepare(PREDECESSOR)?,
            insert: prepare(INSERT)?,
            successor: prepare(SUCCESSOR)?,
            pairs: pairs
                .iter()
                .filter_map(|&pair| {
                    let head = prior.get(&pair)?.head.bucket;
                    Some((pair, PairState { head, pins: prior.pins(pair) }))
                })
                .collect(),
            rewrites: Rewrites::new(),
        })
    }

    /// Checks that the stored row at `bucket`, with `tag`, is the version last written for it, as the write found it
    /// or as this write left it. The free function `ensure_current` gives the rules.
    /// Error cases:
    /// - as for the free function `ensure_current`
    pub(crate) fn ensure_current(
        &self,
        mac: &hmac::Hmac<sha2::Sha256>,
        tx: &Transaction,
        market: MarketId,
        resolution: Resolution,
        bucket: Millis,
        tag: [u8; 16],
    ) -> anyhow::Result<()> {
        let pair = (market, resolution);
        let pins = self.pairs.get(&pair).map(|state| state.pins.as_ref());
        ensure_current(mac, tx, pins, self.rewrites.get(&pair), pair, bucket, tag)
    }

    /// Returns the bucket below `bucket` and its tag. Returns `None` when no bucket is below it.
    /// Error cases:
    /// - the predecessor query fails
    pub(crate) fn predecessor(
        &mut self,
        market: MarketId,
        resolution: Resolution,
        bucket: Millis,
    ) -> anyhow::Result<Option<(Millis, [u8; 16])>> {
        self.predecessor
            .query_row(params![i64::from(market), resolution as i64, bucket], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()
            .with_context(|| format!("reading the {market} {resolution:?} chain below {bucket}"))
    }

    /// Returns the buckets that this write rewrote in place.
    pub(crate) fn into_rewrites(self) -> Rewrites {
        self.rewrites
    }
}

/// Merges `mark` into the `(market, resolution, bucket)` row, which then becomes log-derived. For a log-derived row,
/// the open is unchanged, the high and low widen to include the mark, and the close becomes the mark. A fresh row or a
/// provider-seeded row has all four prices set to the mark.
///
/// A fresh bucket receives a chain link that points to the bucket below it. It also repairs the link of the row above
/// it, where that link was the floor's NULL or crossed the gap that the bucket fills. A row that the host altered
/// fails the write, which then changes nothing. The host may have altered the row's prices, its provenance, a value
/// so that it does not parse, or its chain link.
/// Error cases:
/// - the transaction fails
/// - a stored row fails authentication
/// - a stored price does not parse
/// - a chain link does not resolve
/// - a row that the write builds on is not the version last written for that row
pub(crate) fn merge(
    mac: &hmac::Hmac<sha2::Sha256>,
    tx: &Transaction,
    stmts: &mut MergeStmts<'_>,
    market: MarketId,
    resolution: Resolution,
    bucket: Millis,
    mark: Fixed,
) -> anyhow::Result<()> {
    let row = stmts
        .row_at
        .query_row(params![i64::from(market), resolution as i64, bucket], |row| SnapRow::from_row(row, 0))
        .optional()
        .with_context(|| format!("reading the {market} {resolution:?} bucket at {bucket}"))?;
    let pred = stmts.predecessor(market, resolution, bucket)?;
    let (pred_bucket, pred_tag) = (pred.map(|pred| pred.0), pred.map(|pred| pred.1));
    // Only a write below the head builds on a row that has another row above it. The head itself was checked against
    // its committed anchor when the write began.
    let below_head = stmts.pairs.get(&(market, resolution)).is_some_and(|state| bucket < state.head);
    let (open, high, low, close, prev, prev_tag) = match &row {
        None => {
            let text = mark.to_string();
            (text.clone(), text.clone(), text.clone(), text, pred_bucket, pred_tag)
        }
        Some(row) => {
            // A row whose tag does not match its stored fields was rewritten. A row whose link points to a bucket
            // other than the one actually below it was undermined. Building on either is rejected, so host edits
            // never reach a merge or a signed answer.
            verify_row(mac, market, resolution, row)
                .with_context(|| format!("reading the {market} {resolution:?} bucket at {bucket}"))?;
            ensure!(
                row.prev == pred_bucket,
                "the {market} {resolution:?} chain is broken at {bucket}: its link names a bucket that is no longer below it"
            );
            if below_head {
                stmts.ensure_current(mac, tx, market, resolution, bucket, row.tag)?;
            }
            if row.provenance != Provenance::LogDerived.as_str() {
                // A provider-seeded bucket that the log has a mark for is rebuilt from the log mark alone. A
                // log-derived bucket is therefore exactly what the public log proves.
                let text = mark.to_string();
                (text.clone(), text.clone(), text, mark.to_string(), row.prev, row.prev_tag)
            } else {
                let fixed = |text: &str| {
                    text.parse::<Fixed>().with_context(|| format!("a stored mark {text:?} does not parse"))
                };
                (
                    fixed(&row.open)?.to_string(),
                    fixed(&row.high)?.max(mark).to_string(),
                    fixed(&row.low)?.min(mark).to_string(),
                    mark.to_string(),
                    row.prev,
                    row.prev_tag,
                )
            }
        }
    };
    if row.is_none()
        && below_head
        && let Some((below, below_tag)) = pred
    {
        // A row that fills a gap binds its predecessor's tag, so reject a predecessor that is a restored older version.
        stmts.ensure_current(mac, tx, market, resolution, below, below_tag)?;
    }
    let provenance = Provenance::LogDerived.as_str();
    let tag = tag(
        mac,
        market,
        resolution,
        bucket,
        &Row { open: &open, high: &high, low: &low, close: &close, provenance, prev, prev_tag },
    );
    let fresh = row.is_none();
    stmts
        .insert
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
            tag,
            prev_tag
        ])
        .with_context(|| format!("storing the {market} {resolution:?} bucket at {bucket}"))?;
    let state =
        stmts.pairs.entry((market, resolution)).or_insert_with(|| PairState { head: bucket, pins: Arc::default() });
    if fresh && bucket > state.head {
        state.head = bucket;
    } else if !fresh && (bucket < state.head || state.pins.contains_key(&bucket)) {
        // The changed row has a row above it, or it is a pinned head. Where a row is above it, that row bound the
        // changed row's earlier tag. Either way, the changed row's
        // current tag becomes its pin.
        rewrote(&mut stmts.rewrites, market, resolution, bucket);
    }
    if fresh {
        relink_successor(mac, tx, stmts, market, resolution, bucket, &BTreeSet::from([bucket]))?;
    }
    Ok(())
}

/// Re-links the existing row above a fresh bucket `bucket`, when the insert leaves that row's link stale.
///
/// The successor's authenticated link must point to the greatest existing bucket below the successor. The search for
/// that bucket passes over the rows in `fresh`. A merge passes only the insert itself, and a seed passes every row that
/// it inserted into the pair. Equivalently, the insert must be filling
/// the very gap, or the floor position, that the link records. Any other shape shows a restored or rewritten row,
/// which the writer rejects and never heals. Such shapes include a NULL link with existing rows below it, and a link
/// that points to the insert itself.
///
/// Rows in `fresh`, inserted by the same transaction, are skipped, because they chained to the bucket as they went
/// in.
/// Error cases:
/// - the transaction fails
/// - the successor's row fails authentication
/// - the successor's link does not point to the bucket below it
/// - the successor's row is not the version last written for it, as `ensure_current` lists
pub(crate) fn relink_successor(
    mac: &hmac::Hmac<sha2::Sha256>,
    tx: &Transaction,
    stmts: &mut MergeStmts<'_>,
    market: MarketId,
    resolution: Resolution,
    bucket: Millis,
    fresh: &BTreeSet<Millis>,
) -> anyhow::Result<()> {
    let succ = stmts
        .successor
        .query_row(params![i64::from(market), resolution as i64, bucket], |row| SnapRow::from_row(row, 0))
        .optional()
        .with_context(|| format!("reading the {market} {resolution:?} chain above {bucket}"))?;
    let Some(succ) = succ else { return Ok(()) };
    if fresh.contains(&succ.bucket) {
        return Ok(());
    }
    verify_row(mac, market, resolution, &succ)?;
    let mut below = stmts.predecessor(market, resolution, succ.bucket)?;
    while let Some((b, _)) = below.filter(|(b, _)| fresh.contains(b)) {
        below = stmts.predecessor(market, resolution, b)?;
    }
    ensure!(
        succ.prev == below.map(|below| below.0),
        "the {market} {resolution:?} chain is broken at {}: its link does not name the bucket below it",
        succ.bucket
    );
    stmts.ensure_current(mac, tx, market, resolution, succ.bucket, succ.tag)?;
    // After the insert, the row below the successor is the insert itself, as stored.
    let insert_tag: [u8; 16] = tx
        .query_row(
            "SELECT tag FROM marks WHERE market = ?1 AND resolution = ?2 AND bucket = ?3",
            params![i64::from(market), resolution as i64, bucket],
            |row| row.get(0),
        )
        .with_context(|| format!("reading the {market} {resolution:?} bucket at {bucket}"))?;
    retag(mac, tx, market, resolution, &succ, Some((bucket, insert_tag)))?;
    // A successor that is the head is pinned too.
    rewrote(&mut stmts.rewrites, market, resolution, succ.bucket);
    Ok(())
}
