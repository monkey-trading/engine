//! This module writes and imports frozen copies of the marks cache, taken at a daily snapshot's checkpoint.
//!
//! # Writing a copy
//!
//! The marks task writes a frozen copy through `Store::freeze_keeping`, once the cache holds the marks of every command
//! that the checkpoint covers. A freeze produces two things:
//!
//! - a copy of the cache file beside it, written with `VACUUM INTO`, and named for
//!   the checkpoint's offset;
//! - a `Frozen` value, which holds the cache's committed chain anchors at that moment and the root over the copy's
//!   rows.
//!
//! The freeze finds the root by reading the copy back under the key that wrote it, through `walk` and `root`. The
//! snapshot carries the `Frozen` value, with its anchors and root, under its signature. The copy itself stays beside
//! the cache. `Store::freeze_keeping` retains the copies of the newest `KEPT` listed
//! snapshots and the copy of the snapshot being written, and tries to remove the others. When it cannot read the
//! listing, it retains the newest `KEPT` copies instead. A removal that fails is
//! logged and can leave files behind.
//!
//! # Importing a copy
//!
//! A start from the snapshot imports the copy in place of the cache, through `Store::import_frozen`. The start does so
//! only once both of these hold:
//!
//! - every pair's chain in the copy matches the anchors;
//! - the copy's rows, read in order, give the root.
//!
//! The check needs no key. A start under freshly sealed keys therefore accepts the copy in the same way as a start
//! under the keys that wrote it. A copy that the host rolled back, or altered in any row, is rejected whole.
//!
//! For a snapshot whose anchors have no `root` field, a start checks every row's tag under the key that wrote the
//! copy instead.
//!
//! This module does not write the daily snapshot. `daily_snapshots` writes it, with the `Frozen` value that this module
//! returns.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, ensure};
use engine_core::eip712::B256;
use engine_core::types::{MarketId, Millis};
use rand::RngCore;
use rand::rngs::OsRng;
use rusqlite::{TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use tracing::warn;

mod root;
mod walk;

use crate::history::marks::store::auth::{Epoch, Row, run_mac};
use crate::history::marks::store::chain::anchor_updates;
use crate::history::marks::store::frozen::walk::{Passed, open_copy, walk};
use crate::history::marks::store::setup::read_epoch;
use crate::history::marks::store::{ChainHead, Store, store, tag};
use crate::log::Offset;
use crate::paced::STEP;

/// How many listed snapshots' frozen copies stay beside the cache, three. When the listing cannot be read, the newest
/// `KEPT` copies stay. A start uses the newest snapshot it can. The copies of the days before it serve a start that
/// passes over the newest snapshot.
pub(crate) const KEPT: usize = 3;
/// The prefix of a frozen copy's file name. The checkpoint's offset follows it, in the form that a daily snapshot's
/// name gives it.
const PREFIX: &str = "marks-frozen-";

/// How often `paced` checks whether the copy that SQLite writes has grown a step of bytes since its last sync, every
/// 10 milliseconds.
const PACE_POLL: Duration = Duration::from_millis(10);

/// The cache's committed chain anchors at the moment of a frozen copy. The value holds the copy's run nonce, each
/// pair's anchor, and the root over the copy's rows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Frozen {
    #[serde(with = "hex16")]
    pub epoch: Epoch,
    pub pairs: Vec<FrozenPair>,
    /// The root over the copy's rows, computed by `root`. A start under any key checks the rows against it. The root
    /// is `None` when the snapshot's anchors have no `root` field. A start then checks each row's tag under the key
    /// that wrote the copy instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<B256>,
}

/// One pair's committed anchor, with its floor and head and the rows pinned at their committed tags.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FrozenPair {
    pub market: MarketId,
    /// The resolution's storage tag.
    pub resolution: u8,
    pub floor: FrozenRow,
    pub head: FrozenRow,
    pub pins: Vec<FrozenRow>,
}

/// A row's bucket and authentication tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FrozenRow {
    pub bucket: Millis,
    #[serde(with = "hex16")]
    pub tag: [u8; 16],
}

impl Store {
    /// Runs `freeze_keeping` with no directory of daily snapshots, so the newest `KEPT` copies are retained.
    /// Error cases:
    /// - as `freeze_keeping`
    #[cfg(test)]
    pub(crate) fn freeze(&self, offset: Offset) -> anyhow::Result<Frozen> {
        self.freeze_keeping(offset, None)
    }

    /// Writes a frozen copy of the cache beside it for the checkpoint at `offset`, through `staged_copy`. Returns the
    /// committed anchors that the copy holds, with the root over its rows.
    ///
    /// The function tries to remove a copy that cannot be written, or does not read back as the cache's rows, and logs
    /// a removal that fails. After a successful copy, the function tries to remove the other copies, except these:
    ///
    /// - with `snapshots`, the directory of the daily snapshots, the copies of the newest `KEPT` snapshots it lists,
    ///   and this copy, whose snapshot is not listed yet;
    /// - without `snapshots`, or when the listing of the snapshots cannot be read, the newest `KEPT` copies.
    ///
    /// Error cases:
    /// - a leftover staged copy cannot be removed
    /// - as `staged_copy`
    /// - the directory cannot be synced or listed
    pub(crate) fn freeze_keeping(&self, offset: Offset, snapshots: Option<&Path>) -> anyhow::Result<Frozen> {
        let dir = self.path.parent().context("the marks cache has no directory")?;
        let path = frozen_path(dir, offset);
        let staged = path.with_extension("tmp");
        store::discard(&staged)?;
        let frozen = self.staged_copy(&staged, &path).inspect_err(|_| {
            if let Err(e) = store::discard(&staged) {
                warn!(seq = offset.seq, "a refused frozen marks cache could not be removed: {e:#}");
            }
        })?;
        File::open(dir).and_then(|opened| opened.sync_all()).with_context(|| format!("syncing {}", dir.display()))?;
        prune(dir, snapshots.and_then(|snapshots| listed_copies(dir, snapshots, offset)))?;
        Ok(frozen)
    }

    /// Copies the cache into `staged`. The function then reads the copy back for the root over its rows, through
    /// `walk`. The walk checks each row's tag under this cache's run key and each pair's chain against the anchors. The
    /// root therefore covers only rows that this node wrote, as the anchors record them. Finally, the function renames
    /// the copy to `path`.
    ///
    /// All of the cache's writes run on this store, so nothing commits between the copy and the read of the anchors
    /// after it.
    /// Error cases:
    /// - the copy's path is not UTF-8
    /// - the copy cannot be written, synced or renamed into place
    /// - the cache's run nonce cannot be read
    /// - the copy does not read back as the cache's rows under its anchors
    fn staged_copy(&self, staged: &Path, path: &Path) -> anyhow::Result<Frozen> {
        let target = staged.to_str().context("the frozen copy's path is not UTF-8")?;
        paced(staged, || self.conn.execute("VACUUM INTO ?1", [target])).context("copying the marks cache")?;
        File::open(staged).and_then(|file| file.sync_all()).context("syncing the frozen marks cache")?;
        let mut frozen = self.anchored(read_epoch(&self.conn)?);
        let copy = open_copy(staged, &self.schema, &frozen).context("reading the frozen marks cache back")?;
        let (_, root) = walk(&copy, &frozen, Some(&self.mac), |passed| Ok(passed.row.tag))
            .context("reading the frozen marks cache back")?;
        drop(copy);
        frozen.root = Some(root);
        fs::rename(staged, path).with_context(|| format!("publishing {}", path.display()))?;
        Ok(frozen)
    }

    /// Returns the current committed anchors of every pair, under the run nonce `epoch`, with no root yet.
    fn anchored(&self, epoch: Epoch) -> Frozen {
        let anchors = self.prior_anchors();
        let pairs = anchors
            .iter()
            .map(|(&(market, resolution), anchor)| {
                let row = |head: ChainHead| FrozenRow { bucket: head.bucket, tag: head.tag };
                let pins = anchors.pins((market, resolution));
                let pins = pins.iter().map(|(&bucket, &tag)| FrozenRow { bucket, tag }).collect();
                FrozenPair {
                    market,
                    resolution: resolution as u8,
                    floor: row(anchor.floor),
                    head: row(anchor.head),
                    pins,
                }
            })
            .collect();
        Frozen { epoch, pairs, root: None }
    }

    /// Imports the frozen copy at `copy` into this cache, which holds nothing yet. The import requires every pair's
    /// chain to match `frozen`, and the rows to be the ones that `frozen`'s root covers. The checks are:
    ///
    /// - each row points to the row below it and binds the tag that row carries, unless that row is pinned;
    /// - every pinned row carries its pin;
    /// - each pair's floor and head are its anchor's, with no pair more or fewer;
    /// - the root over the rows, read in order, is `frozen`'s.
    ///
    /// These checks hold under any key, so a start under freshly sealed keys accepts the copy. For a snapshot that
    /// carries no root, each row's tag must instead authenticate under the key that wrote it. That key is derived from
    /// the copy's run nonce, which is `frozen`'s, and from this cache's marks key.
    ///
    /// Each row is re-tagged as it is imported, in the same way as `import_prior` re-tags a prior cache's rows. The
    /// new tags use a run nonce drawn for the import, and the cache adopts that nonce only once every row is proven.
    /// When the import proves rows against the root, it proves them only at the end, and writes them before then.
    /// SQLite may spill those rows to the host's disk. Before a row is proven, it therefore never carries a tag under a
    /// nonce that the cache stores.
    ///
    /// The rows and the backfill markers go in one transaction, which a rejection rolls back. A row that fails
    /// therefore leaves nothing imported and the cache's nonce unchanged. The copy is opened read-only and never
    /// modified.
    /// Error cases:
    /// - the copy cannot be read
    /// - the cache's file holds a schema this code did not create
    /// - the cache already holds marks
    /// - the copy holds another schema or another run nonce
    /// - a row or pair fails the check
    /// - the rows read are not the ones `frozen`'s root covers
    /// - the import cannot be written
    pub(crate) fn import_frozen(&mut self, copy: &Path, frozen: &Frozen) -> anyhow::Result<usize> {
        let from = open_copy(copy, &self.schema, frozen)?;
        let tags = frozen.root.is_none().then(|| run_mac(&self.mac_key, &frozen.epoch));
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate).context("starting the import")?;
        store::check_schema(&tx, &self.schema, &self.path)?;
        let held: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM marks)", [], |row| row.get(0)).context("reading")?;
        ensure!(!held, "the cache it would go into already holds marks");
        let mut insert = tx
            .prepare(
                "INSERT INTO marks (market, resolution, bucket, open, high, low, close, provenance, prev_bucket, tag, prev_tag)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )
            .context("preparing the frozen marks import")?;
        let mut nonce = Epoch::default();
        OsRng.fill_bytes(&mut nonce);
        let (next, mut imported) = (run_mac(&self.mac_key, &nonce), 0);
        let (pairs, root) = walk(&from, frozen, tags.as_ref(), |Passed { market, resolution, row, prev_tag }| {
            let retagged = tag(&next, market, resolution, row.bucket, &Row { prev_tag, ..row.fields() });
            insert
                .execute(params![
                    i64::from(market),
                    resolution as i64,
                    row.bucket,
                    row.open,
                    row.high,
                    row.low,
                    row.close,
                    row.provenance,
                    row.prev,
                    retagged,
                    prev_tag
                ])
                .with_context(|| format!("importing the frozen {market} {resolution:?} bucket at {}", row.bucket))?;
            imported += 1;
            Ok(retagged)
        })?;
        if let Some(signed) = frozen.root {
            ensure!(root == signed, "its rows are not the ones the daily snapshot's root covers");
        }
        drop(insert);
        tx.execute("UPDATE epoch SET nonce = ?1 WHERE id = 0", [nonce]).context("drawing the run nonce")?;
        copy_markers(&from, &tx)?;
        let updates = anchor_updates(&tx, &pairs, &Default::default(), false)?;
        let mut committed = self.anchors.lock().expect("the marks chain anchors are never poisoned");
        tx.commit().context("committing the frozen marks import")?;
        committed.apply(updates);
        drop(committed);
        self.mac = next;
        Ok(imported)
    }
}

/// Copies the backfill markers of the copy `from` into the import `tx`.
/// Error cases:
/// - the markers cannot be read or written
fn copy_markers(from: &rusqlite::Connection, tx: &rusqlite::Transaction<'_>) -> anyhow::Result<()> {
    let columns = "market, venue, symbol, at, depth_1m, depth_1h, depth_1d, retention_1s, retention_1m, retention_1h, retention_1d";
    let mut read = from.prepare(&format!("SELECT {columns} FROM backfilled")).context("reading the markers")?;
    let mut insert = tx
        .prepare(&format!("INSERT INTO backfilled ({columns}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)"))
        .context("preparing the marker import")?;
    let mut rows = read.query([]).context("reading the markers")?;
    while let Some(row) = rows.next().context("reading the markers")? {
        let values: Vec<rusqlite::types::Value> =
            (0..11).map(|column| row.get(column)).collect::<Result<_, _>>().context("reading a marker")?;
        insert.execute(rusqlite::params_from_iter(values)).context("importing a backfill marker")?;
    }
    Ok(())
}

/// Returns the path of the frozen copy for the checkpoint at `offset` in `dir`, the cache's directory.
pub(crate) fn frozen_path(dir: &Path, offset: Offset) -> PathBuf {
    dir.join(format!("{PREFIX}{:020}-{:010}.sqlite", offset.seq, offset.index))
}

/// Runs `write`, which writes the file at `path`. Meanwhile, the function checks the file's size every `PACE_POLL`. It
/// tries to sync the file's data each time the file has grown a step, `paced::STEP`, past its last sync.
fn paced<T>(path: &Path, write: impl FnOnce() -> T) -> T {
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let (mut file, mut synced) = (None, 0u64);
            while !done.load(Ordering::Acquire) {
                std::thread::sleep(PACE_POLL);
                if file.is_none() {
                    file = File::open(path).ok();
                }
                let Some(opened) = &file else { continue };
                let Ok(len) = opened.metadata().map(|metadata| metadata.len()) else { continue };
                if len >= synced + STEP as u64 && opened.sync_data().is_ok() {
                    synced = len;
                }
            }
        });
        let written = write();
        done.store(true, Ordering::Release);
        written
    })
}

/// Returns the frozen copies in `dir` that a start from the daily snapshots in `snapshots` may use. These are the
/// copies of the newest `KEPT` snapshots listed, and the copy at `offset`, whose snapshot is not listed yet. Returns
/// `None` when the listing cannot be read, and the caller then retains the newest `KEPT` copies.
fn listed_copies(dir: &Path, snapshots: &Path, offset: Offset) -> Option<BTreeSet<PathBuf>> {
    let listed = crate::daily_snapshots::read_manifest(snapshots)
        .inspect_err(|e| warn!("the daily snapshots cannot be listed for their frozen marks copies: {e:#}"))
        .ok()?;
    let newest = listed.iter().rev().take(KEPT).map(|listing| Offset { seq: listing.seq, index: listing.index });
    Some(newest.chain(std::iter::once(offset)).map(|offset| frozen_path(dir, offset)).collect())
}

/// Tries to remove the frozen copies in `dir` other than those in `keep`. Without `keep`, the function tries to remove
/// the copies past the newest `KEPT`. It also tries to remove any copy that a crash left staged. A removal that fails
/// is logged and can leave files behind.
/// Error cases:
/// - the directory cannot be listed
fn prune(dir: &Path, keep: Option<BTreeSet<PathBuf>>) -> anyhow::Result<()> {
    let mut copies = Vec::new();
    for entry in fs::read_dir(dir).with_context(|| format!("listing {}", dir.display()))? {
        let name = entry.with_context(|| format!("listing {}", dir.display()))?.file_name();
        let Some(name) = name.to_str().filter(|name| name.starts_with(PREFIX)) else { continue };
        match name.strip_suffix(".tmp") {
            Some(_) => copies.push((true, dir.join(name))),
            None if name.ends_with(".sqlite") => copies.push((false, dir.join(name))),
            None => {}
        }
    }
    // The names sort in the same order as their offsets.
    copies.sort_unstable_by(|a, b| b.1.cmp(&a.1));
    let held = copies.iter().filter(|(staged, _)| !staged).count();
    let held_copies = copies.iter().filter(|(staged, _)| !staged).map(|(_, path)| path);
    let stale: Vec<&PathBuf> = match &keep {
        Some(keep) => held_copies.filter(|path| !keep.contains(*path)).collect(),
        None => held_copies.skip(KEPT).collect(),
    };
    for path in copies.iter().filter(|(staged, _)| *staged).map(|(_, path)| path).chain(stale) {
        if let Err(e) = store::discard(path) {
            warn!(held, "a frozen marks cache could not be removed: {e:#}");
        }
    }
    Ok(())
}

/// Writes a 16-byte value as hex and reads it back.
mod hex16 {
    use serde::{Deserialize, Deserializer, Serializer};

    /// Writes `value` as hex.
    /// Error cases:
    /// - the serializer fails
    pub(super) fn serialize<S: Serializer>(value: &[u8; 16], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&hex::encode(value))
    }

    /// Reads a value that `serialize` wrote.
    /// Error cases:
    /// - the value is not the hex of 16 bytes
    pub(super) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[u8; 16], D::Error> {
        let mut value = [0; 16];
        hex::decode_to_slice(String::deserialize(deserializer)?, &mut value).map_err(serde::de::Error::custom)?;
        Ok(value)
    }
}
