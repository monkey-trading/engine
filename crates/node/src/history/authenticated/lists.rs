//! This module creates, extends and shortens the dense lists of the authenticated index.
//!
//! Every read goes through an overlay, so each value is proved against the old root or is a write the current
//! stage made. A list is created with a fresh list generation when its metadata is absent. The metadata is absent
//! when a proof shows that the old root holds none, or when the current stage has deleted it.
//!
//! A list's metadata records the list's first rank, `lo`, and the rank after its last, `hi`. New events are appended
//! at `hi`. Expiry removes events from `lo`, which holds the list's oldest event.
//!
//! This module does not store an event's payload. `blobs` stores each event's JSON in payload chunks.

use anyhow::{Context, Result, ensure};

use crate::history::authenticated::model::{ListId, Metadata, Position, Row};
use crate::history::authenticated::overlay::Overlay;
use crate::history::authenticated::state::State;

/// Returns the metadata of `list`. Metadata that is present is validated. Returns `None` when a proof shows that the
/// old root holds no metadata for `list`, or when the current stage has deleted the metadata.
/// Error cases:
/// - the storage, the proof or the decoding fails
/// - the list holds no rank
/// - the list's generation has not been allocated
pub(super) fn metadata(overlay: &mut Overlay, list: ListId, state: &State) -> Result<Option<Metadata>> {
    let meta: Option<Metadata> = overlay.read(&list.key())?;
    if let Some(meta) = &meta {
        meta.validate(state)?;
    }
    Ok(meta)
}

/// Returns the header at `rank` of `list`, which must be present. A missing rank inside the list is an error, so
/// it can never make a successful result shorter.
/// Error cases:
/// - the rank is outside the list
/// - the storage fails
/// - the value is absent, unproved or malformed
/// - the header is invalid for `list`, as `Row::validate` checks, which includes a header of another list
pub(super) fn row(overlay: &mut Overlay, list: ListId, meta: &Metadata, rank: u64, state: &State) -> Result<Row> {
    ensure!(meta.lo <= rank && rank < meta.hi, "history rank outside dense interval");
    let row: Row = overlay.read(&meta.position(rank).key())?.context("missing required history rank")?;
    row.validate(list, state)?;
    Ok(row)
}

/// Appends `value` to `list` and returns its position. When the list's metadata is absent, as `metadata` defines it,
/// a fresh list generation is allocated for the list first.
/// Error cases:
/// - `value` is invalid for `list`, as `Row::validate` checks
/// - reading the list's metadata or its last header fails, as for `metadata` and `row`
/// - the storage, or a proof of an old value, fails
/// - the cursor does not increase
/// - the timestamp decreases
/// - the new rank is already occupied
/// - a counter overflows
pub(super) fn append(overlay: &mut Overlay, list: ListId, value: &Row, state: &mut State) -> Result<Position> {
    value.validate(list, state)?;
    let mut meta = match metadata(overlay, list, state)? {
        Some(meta) => {
            let tail = row(overlay, list, &meta, meta.hi - 1, state)?;
            ensure!(tail.cursor < value.cursor && tail.ts <= value.ts, "unordered history append");
            meta
        }
        None => {
            let generation = state.next_generation;
            state.next_generation = generation.checked_add(1).context("history generation overflow")?;
            Metadata { generation, lo: 0, hi: 0 }
        }
    };
    let position = meta.position(meta.hi);
    ensure!(overlay.read::<Row>(&position.key())?.is_none(), "new history rank is occupied");
    meta.hi = meta.hi.checked_add(1).context("history rank overflow")?;
    overlay.put(position.key(), value)?;
    overlay.put(list.key(), &meta)?;
    Ok(position)
}

/// Removes the oldest rank of `list`, which a proved queue item references at `position`. The list's metadata is
/// deleted once its last rank is removed.
/// Error cases:
/// - reading the list's metadata or the header at `position` fails, as for `metadata` and `row`
/// - the list's metadata is missing
/// - the generation differs
/// - `position` is not the list's oldest rank
/// - the header at that rank is not `expected`
/// - the storage, or a proof of an old value, fails
pub(super) fn pop(
    overlay: &mut Overlay,
    list: ListId,
    position: Position,
    expected: &Row,
    state: &State,
) -> Result<()> {
    let mut meta = metadata(overlay, list, state)?.context("queue references missing history list")?;
    ensure!(meta.generation == position.generation && meta.lo == position.rank, "queue does not reference list head");
    ensure!(row(overlay, list, &meta, position.rank, state)? == *expected, "queue/list history payload mismatch");
    overlay.delete(position.key())?;
    meta.lo = meta.lo.checked_add(1).context("history rank overflow")?;
    if meta.lo == meta.hi {
        overlay.delete(list.key())?;
    } else {
        overlay.put(list.key(), &meta)?;
    }
    Ok(())
}
