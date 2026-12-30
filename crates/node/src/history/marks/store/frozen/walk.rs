//! This module walks a frozen copy's rows. A walk reads every row once, in the order the copy is read, and does
//! three things:
//!
//! - it checks each pair's chain against the anchors that a daily snapshot carries;
//! - it checks each row's tag under a run key, when one is given;
//! - it adds every row to the root over the rows, `Root`.
//!
//! The freeze walks its copy under the key that wrote it, to find the root that the snapshot carries. A start walks
//! the copy it imports to check the rows against that root. For a snapshot that carries no root, the start walks the
//! copy under its own key instead.
//!
//! This module does not import or remove a copy. `frozen` does that.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, bail, ensure};
use engine_core::eip712::B256;
use engine_core::types::MarketId;
use rusqlite::Connection;

use crate::history::marks::Resolution;
use crate::history::marks::store::auth::Pins;
use crate::history::marks::store::chain::verify_row;
use crate::history::marks::store::frozen::root::Root;
use crate::history::marks::store::frozen::{Frozen, FrozenRow};
use crate::history::marks::store::setup::read_epoch;
use crate::history::marks::store::{ChainAnchor, ChainHead, Mac, SCHEMA_VERSION, SnapRow, read_only, store};
use crate::history::store::SchemaRow;

/// One row that the walk of a frozen copy passed, in order. It holds the row's pair, the row as the copy holds it,
/// and the tag of the row below it as the import binds it. That tag is `None` for the pair's floor.
pub(super) struct Passed<'a> {
    pub market: MarketId,
    pub resolution: Resolution,
    pub row: &'a SnapRow,
    pub prev_tag: Option<[u8; 16]>,
}

/// The state of the walk over one pair's rows in a frozen copy. It holds the pair's anchor, the last row read, and that
/// row's tag as imported. It also holds the pins that the frozen value records for the pair, and a count of the pins
/// that the walk has met.
struct Walk {
    pair: (MarketId, Resolution),
    anchor: ChainAnchor,
    pins: Pins,
    last: SnapRow,
    imported: [u8; 16],
    pinned: usize,
}

impl Walk {
    /// Starts the walk of `pair`'s chain at its first row, `row`, which must be the floor that `anchor` records.
    /// Returns the walk, and the imported tag of the row below `row`, which is `None` for the floor.
    /// Error cases:
    /// - the row is not the anchored floor
    /// - the row points to a row below it
    /// - the row is pinned at another tag
    fn start(
        pair: (MarketId, Resolution),
        anchor: ChainAnchor,
        pins: Pins,
        row: SnapRow,
    ) -> anyhow::Result<(Self, Option<[u8; 16]>)> {
        ensure!(
            (row.bucket, row.tag) == (anchor.floor.bucket, anchor.floor.tag),
            "the {pair:?} chain's floor is not the one the daily snapshot anchors"
        );
        ensure!(row.prev.is_none() && row.prev_tag.is_none(), "the {pair:?} chain's floor names a row below it");
        let walk = Self { pair, anchor, pins, last: row, imported: [0; 16], pinned: 0 };
        Ok((walk.pinning()?, None))
    }

    /// Advances the walk to `row`, the next row of its pair. The row must point to the last row and bind the tag that
    /// the last row carries, unless the last row is pinned. Returns the walk, and the imported tag of the
    /// last row, which is the row below `row`.
    /// Error cases:
    /// - the row's link points to another bucket
    /// - the row's link binds another version of the row below it
    /// - the row is pinned at another tag
    fn step(self, row: SnapRow) -> anyhow::Result<(Self, Option<[u8; 16]>)> {
        let pair = self.pair;
        ensure!(row.prev == Some(self.last.bucket), "the {pair:?} chain is broken at {}", row.bucket);
        ensure!(
            self.pins.contains_key(&self.last.bucket) || row.prev_tag == Some(self.last.tag),
            "the {pair:?} bucket at {} binds another version of the one below it",
            row.bucket
        );
        let imported = Some(self.imported);
        Ok((Self { last: row, ..self }.pinning()?, imported))
    }

    /// Returns this walk, with its last row counted if that row is pinned.
    /// Error cases:
    /// - the row is pinned at another tag
    fn pinning(mut self) -> anyhow::Result<Self> {
        if let Some(pinned) = self.pins.get(&self.last.bucket) {
            ensure!(
                *pinned == self.last.tag,
                "the {:?} bucket at {} is not its pinned version",
                self.pair,
                self.last.bucket
            );
            self.pinned += 1;
        }
        Ok(self)
    }

    /// Ends the walk of its pair at its last row. That row must be the head that the anchor records, and the walk
    /// must have met every pin.
    /// Error cases:
    /// - the last row is not the anchored head
    /// - a pinned row was not met
    fn end(self) -> anyhow::Result<()> {
        let pair = self.pair;
        ensure!(
            (self.last.bucket, self.last.tag) == (self.anchor.head.bucket, self.anchor.head.tag),
            "the {pair:?} chain's head is not the one the daily snapshot anchors"
        );
        ensure!(self.pinned == self.pins.len(), "the {pair:?} chain lacks a row the daily snapshot pins");
        Ok(())
    }
}

/// Opens the frozen copy at `copy` read-only, after checking that it holds this build's schema, `schema`, and the
/// run nonce that `frozen` records.
/// Error cases:
/// - the copy cannot be read
/// - the copy holds another schema or another run nonce
pub(super) fn open_copy(copy: &Path, schema: &[SchemaRow], frozen: &Frozen) -> anyhow::Result<Connection> {
    let from = read_only(copy)?;
    let version: i64 = from.pragma_query_value(None, "user_version", |row| row.get(0)).context("reading it")?;
    ensure!(version == SCHEMA_VERSION, "it holds marks schema {version}, not {SCHEMA_VERSION}");
    store::check_schema(&from, schema, copy)?;
    ensure!(read_epoch(&from)? == frozen.epoch, "its run nonce is not the one the daily snapshot names");
    Ok(from)
}

/// Reads the rows of the frozen copy `from` in key order, and passes each row to `take`. `take` returns the tag that
/// the import binds the row to. When `tags` is given, each row's tag must authenticate under it. Each pair's chain
/// must be the one that `frozen` anchors, as `Walk` checks, with no pair more or fewer. Returns the pairs walked and
/// the root over every row read, computed by `Root`.
/// Error cases:
/// - a row does not read
/// - a row is out of order
/// - a tag fails `tags`
/// - a pair's chain is not the one `frozen` anchors
/// - `frozen` contains a resolution this build does not keep
/// - `frozen` contains a pair twice
/// - a pair it anchors holds no row
/// - `take` fails
pub(super) fn walk(
    from: &Connection,
    frozen: &Frozen,
    tags: Option<&Mac>,
    mut take: impl FnMut(Passed<'_>) -> anyhow::Result<[u8; 16]>,
) -> anyhow::Result<(BTreeSet<(MarketId, Resolution)>, B256)> {
    let mut anchors = anchored(frozen)?;
    let mut read = from
        .prepare(
            "SELECT market, resolution, bucket, open, high, low, close, provenance, prev_bucket, tag, prev_tag
             FROM marks ORDER BY market, resolution, bucket",
        )
        .context("reading the frozen marks")?;
    let mut rows = read.query([]).context("reading the frozen marks")?;
    let (mut walk, mut pairs, mut root): (Option<Walk>, BTreeSet<_>, Root) = (None, BTreeSet::new(), Root::default());
    while let Some(row) = rows.next().context("reading the frozen marks")? {
        let (market, resolution) = (row.get::<_, MarketId>(0)?, row.get::<_, i64>(1)?);
        let resolution = u8::try_from(resolution).ok().and_then(Resolution::from_tag).context("a resolution")?;
        let pair = (market, resolution);
        let row = SnapRow::from_row(row, 2).context("reading a frozen mark")?;
        if let Some(mac) = tags {
            verify_row(mac, market, resolution, &row)?;
        }
        root.add(market, resolution, &row)?;
        let below = match walk.take() {
            Some(walking) if walking.pair == pair => Some(walking),
            passed => {
                passed.map(Walk::end).transpose()?;
                None
            }
        };
        let (next, prev_tag) = match below {
            Some(below) => below.step(row)?,
            None => {
                let (anchor, pins) = anchors.remove(&pair).with_context(|| format!("no anchor names {pair:?}"))?;
                ensure!(pairs.insert(pair), "the {pair:?} rows are not in order");
                Walk::start(pair, anchor, pins, row)?
            }
        };
        let imported = take(Passed { market, resolution, row: &next.last, prev_tag })?;
        walk = Some(Walk { imported, ..next });
    }
    walk.map(Walk::end).transpose()?;
    if let Some(pair) = anchors.keys().next() {
        bail!("the {pair:?} chain the daily snapshot anchors holds no row");
    }
    Ok((pairs, root.finish()))
}

/// Returns each pair's anchor and pins from `frozen`.
/// Error cases:
/// - a pair has a resolution this build does not keep
/// - a pair appears twice
fn anchored(frozen: &Frozen) -> anyhow::Result<BTreeMap<(MarketId, Resolution), (ChainAnchor, Pins)>> {
    let mut anchors = BTreeMap::new();
    for pair in &frozen.pairs {
        let resolution = Resolution::from_tag(pair.resolution).context("a resolution this build does not keep")?;
        let head = |row: FrozenRow| ChainHead { bucket: row.bucket, tag: row.tag };
        let anchor = ChainAnchor { floor: head(pair.floor), head: head(pair.head) };
        let pins = pair.pins.iter().map(|row| (row.bucket, row.tag)).collect();
        ensure!(anchors.insert((pair.market, resolution), (anchor, pins)).is_none(), "a pair is named twice");
    }
    Ok(anchors)
}
