//! This module resets the marks cache for the recovery re-derivation. The reset deletes every log-derived bucket and
//! re-chains the rows that survive, so the cache rebuilds exactly what the verified log proves.
//!
//! The reset first takes a snapshot of the rows that the delete reasons over. A surviving row whose link points to a
//! bucket that this delete removed is re-linked. A surviving row whose link points to a bucket that vanished in any
//! other way makes the reset fail, so the reset never heals a host deletion. Every pair is validated against its
//! committed anchor before anything changes.
//!
//! The survivors are re-bound from end to end. Each survivor's link and recorded predecessor tag are set to the row
//! actually below it. No earlier pin therefore outlives the reset.
//!
//! Each call takes one verified snapshot of the whole cache, which costs time linear in the cache's size. The snapshot
//! is taken whole because the validation must come before the delete. The retentions of the 1s, 1m and 1h
//! buckets limit the snapshot's size. The 1d buckets have no retention by default, so the snapshot grows with them. The
//! call then reuses that snapshot for both the link check and the delete.
//!
//! Startup's validation and the reset each read the file afresh. Nothing carries a snapshot between them, because the
//! host can rewrite the file in between.
//!
//! This module does not write the deleted buckets again. `marks::Seeder` writes them from recovery's replay of the
//! log.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, ensure};
use rusqlite::Transaction;

use engine_core::types::{MarketId, Millis};

use crate::history::marks::Provenance;
use crate::history::marks::Resolution;
use crate::history::marks::store::chain::{ChainUpdates, RETAG, anchor_updates, check_anchors, retag_with, verify_row};
use crate::history::marks::store::{ChainAnchors, SnapRow};

/// Validates every pair's chain as the file holds it. Every row must authenticate, and every link must point to the
/// row actually below it. The rows that a later delete removes are validated in the same pass. A hole that the file
/// already carries is therefore rejected here, before any change.
/// Error cases:
/// - the snapshot query fails
/// - a stored row does not decode
/// - a stored resolution is out of range
/// - a stored row fails authentication
/// - a link points to a bucket that is already missing
pub(crate) fn validate_chains(mac: &hmac::Hmac<sha2::Sha256>, tx: &Transaction) -> anyhow::Result<()> {
    check_links(&snapshot_all(mac, tx)?)
}

/// Checks that every link of an already verified snapshot points to the row actually below it.
/// Error cases:
/// - a link points to a bucket that is already missing
fn check_links(snapshot: &Snapshot) -> anyhow::Result<()> {
    for ((market, resolution), rows) in snapshot {
        let mut actual = None;
        for row in rows {
            ensure!(
                row.prev == actual,
                "the {market} {resolution:?} chain is broken at {}: its link names a bucket that is already missing",
                row.bucket
            );
            actual = Some(row.bucket);
        }
    }
    Ok(())
}

/// Deletes every log-derived bucket and re-chains the rows that survive, so that a recovery re-derivation rebuilds
/// exactly what the verified log proves. Returns how many rows were removed, with the anchor updates to publish with
/// the commit.
///
/// The function first takes a snapshot of the rows that the delete reasons over. A surviving row whose link points to
/// a bucket that this delete removed is re-linked. A surviving row whose link points to a bucket that vanished in any
/// other way makes the reset fail, so the reset never heals a host deletion. Every pair is validated against its
/// committed anchor before anything changes.
/// Error cases:
/// - the transaction fails
/// - a stored row does not decode
/// - a stored resolution is out of range
/// - a stored row fails authentication
/// - a link points to a bucket this delete did not remove
/// - a pair's floor or head cannot be read
/// - a pair does not match its committed anchor
pub(crate) fn reset_log_derived(
    mac: &hmac::Hmac<sha2::Sha256>,
    next: &hmac::Hmac<sha2::Sha256>,
    tx: &Transaction,
    prior: &ChainAnchors,
) -> anyhow::Result<(usize, ChainUpdates)> {
    let snapshot = snapshot_all(mac, tx)?;
    check_links(&snapshot)?;
    let pairs: BTreeSet<(MarketId, Resolution)> = snapshot.keys().chain(prior.keys()).copied().collect();
    check_anchors(tx, prior, &pairs)?;
    let deleted: BTreeSet<(MarketId, Resolution, Millis)> = snapshot
        .iter()
        .flat_map(|((market, resolution), rows)| {
            rows.iter()
                .filter(|row| row.provenance == Provenance::LogDerived.as_str())
                .map(move |row| (*market, *resolution, row.bucket))
        })
        .collect();
    let removed = tx
        .execute("DELETE FROM marks WHERE provenance = ?1", [Provenance::LogDerived.as_str()])
        .context("resetting log-derived marks")?;
    // `check_links` covered every link, including the links on rows that this delete removes. The delete also removes
    // every reference to those rows. Without that check, a row whose own link points to a missing bucket would let
    // the delete launder a host deletion into a clean re-chain.
    rebind(next, tx, &snapshot, &deleted)?;
    let updates = anchor_updates(tx, &pairs, &Default::default(), true)?;
    Ok((removed, updates))
}

/// Re-tags every row of `snapshot` that is not in `deleted`. The re-tag uses `mac`, which is the new run key. Each
/// row's link is set to
/// the survivor actually below it. The link changes only where the row's predecessor is a row that the delete
/// removed. The tag that each row records is set to the tag that the survivor below carries after its re-tag. No
/// earlier pin and no earlier version therefore outlives the re-tag.
/// Error cases:
/// - an update fails
fn rebind(
    mac: &hmac::Hmac<sha2::Sha256>,
    tx: &Transaction,
    snapshot: &Snapshot,
    deleted: &BTreeSet<(MarketId, Resolution, Millis)>,
) -> anyhow::Result<()> {
    let mut update = tx.prepare(RETAG).context("preparing the re-tag")?;
    for ((market, resolution), rows) in snapshot {
        let mut pred: Option<(Millis, [u8; 16])> = None;
        for row in rows {
            if deleted.contains(&(*market, *resolution, row.bucket)) {
                continue;
            }
            let tag = retag_with(&mut update, mac, *market, *resolution, row, pred)?;
            pred = Some((row.bucket, tag));
        }
    }
    Ok(())
}

/// Every pair's rows, verified and in bucket order. A re-chain of the whole cache reasons over this snapshot.
type Snapshot = BTreeMap<(MarketId, Resolution), Vec<SnapRow>>;

/// Reads the whole cache as a `Snapshot`.
/// Error cases:
/// - the transaction fails
/// - a stored row does not decode
/// - a stored resolution is out of range
/// - a stored row fails authentication
fn snapshot_all(mac: &hmac::Hmac<sha2::Sha256>, tx: &Transaction) -> anyhow::Result<Snapshot> {
    let mut pairs = Snapshot::new();
    let mut stmt = tx
        .prepare("SELECT market, resolution, bucket, open, high, low, close, provenance, prev_bucket, tag, prev_tag FROM marks ORDER BY market, resolution, bucket")
        .context("snapshotting the marks cache")?;
    let rows = stmt
        .query_map([], |row| Ok((row.get::<_, MarketId>(0)?, row.get::<_, i64>(1)?, SnapRow::from_row(row, 2)?)))
        .context("snapshotting the marks cache")?;
    for row in rows {
        let (market, resolution, row) = row.context("snapshotting the marks cache")?;
        let resolution = Resolution::from_tag(u8::try_from(resolution).context("a stored resolution is out of range")?)
            .context("a stored resolution is out of range")?;
        verify_row(mac, market, resolution, &row)?;
        pairs.entry((market, resolution)).or_default().push(row);
    }
    Ok(pairs)
}
