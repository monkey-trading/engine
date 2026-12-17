//! The prefix points through a checkpoint's interval, which a v3 checkpoint signs the root of, so a dispute names
//! one range of commands between two points and a command's place proves in that range's hashes alone.
//!
//! A point is a seq and the cumulative command prefix after it. Walking the log, each command adds one command and
//! the bytes its prefix digest hashes (`command_identity`) to a counter, and a point falls after the command that
//! takes the counter to `POINT_COMMANDS` commands or `POINT_BYTES` bytes; every checkpoint entry is a point at its
//! seq too. Each point starts the counter again. A checkpoint over parent P has as its points P's, every point
//! strictly between P's seq and its own, and its own; with no parent, the first is `(0, 0)`, the prefix before any
//! command. Because every checkpoint entry is a point, the points between two checkpoints depend only on the log
//! between them, whichever checkpoint a later one names as its parent. A parent the log holds no entry for, the
//! vault's checkpoint a promotion fixed (`replay::unheld`), is no point and starts no counter: its point is the
//! prefix the log holds at its seq.
//!
//! The root: each point's leaf is `keccak256("engine.checkpoint.point.v1" ‖ seq ‖ prefix)`, the leaves are padded
//! with zero words to a power of two, each node is `keccak256(left ‖ right)`, and the root is
//! `keccak256("engine.checkpoint.points.v1" ‖ count ‖ tree root)`, which binds how many points there are.

use std::collections::BTreeMap;

use anyhow::ensure;
use engine_core::eip712::B256;
use serde::{Deserialize, Serialize};
use sha3::{Digest, Keccak256};

use crate::log::CheckpointParent;

/// The commands after the last point that place the next one.
pub(crate) const POINT_COMMANDS: u64 = 1_000;
/// The bytes of command entries after the last point that place the next one: 1 MiB.
pub(crate) const POINT_BYTES: u64 = 1 << 20;

/// One point: a seq and the cumulative command prefix after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Point {
    pub seq: u64,
    pub prefix: B256,
}

/// The points a walk of a log has recorded, from where it started, and the counter since the last of them.
#[derive(Clone, Debug)]
pub(crate) struct Points {
    /// Every point from `floor` on, by seq: the latest `capacity` of them.
    points: BTreeMap<u64, B256>,
    /// The seq from which `points` holds every point; `None` while it holds all of them from the log's start.
    floor: Option<u64>,
    capacity: usize,
    /// The commands, and their bytes, since the last point.
    commands: u64,
    bytes: u64,
}

/// The points a recovery cache carries: every point from `from` on, or from the log's start when `None`, the last of
/// them its own checkpoint's, so a start from the cache holds the points back to the checkpoint the vault had finalized
/// when it was captured, and every parent a supersession can return the gate to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CarriedPoints {
    pub from: Option<u64>,
    pub points: Vec<(u64, B256)>,
}

impl CarriedPoints {
    /// Whether the last point is `(seq, prefix)`: the cache's checkpoint and the prefix after it.
    pub(crate) fn ends_at(&self, seq: u64, prefix: B256) -> bool {
        self.points.last() == Some(&(seq, prefix))
    }
}

impl Default for Points {
    /// A walk from the log's start (`from_start`).
    fn default() -> Self {
        Self::from_start()
    }
}

impl Points {
    /// How many points a walk retains: as many as cover days of launch flow, so the parent of any checkpoint a
    /// node may still sign over is held (2,048 in tests, so a test can pass it).
    pub(crate) const CAPACITY: usize = if cfg!(test) { 2_048 } else { 1 << 16 };

    /// A walk from the log's start, which has recorded every point.
    pub(crate) fn from_start() -> Self {
        Self { points: BTreeMap::new(), floor: None, capacity: Self::CAPACITY, commands: 0, bytes: 0 }
    }

    /// A walk from the checkpoint at `seq`, after which the prefix is `prefix`: a start from a snapshot or a
    /// recovery cache, which holds the points from that checkpoint, its own included.
    pub(crate) fn from_checkpoint(seq: u64, prefix: B256) -> Self {
        let mut points = Self { floor: Some(seq), ..Self::from_start() };
        points.checkpoint(seq, prefix);
        points
    }

    /// A walk resumed from `carried`, whose last point is a checkpoint's, so the counter starts there.
    pub(crate) fn resumed(carried: &CarriedPoints) -> Self {
        Self { points: carried.points.iter().copied().collect(), floor: carried.from, ..Self::from_start() }
    }

    /// The points from `from` on, or from the log's start when `None`, while the walk holds them all.
    pub(crate) fn carried(&self, from: Option<u64>) -> Option<CarriedPoints> {
        let held = match (self.floor, from) {
            (None, _) => true,
            (Some(floor), Some(from)) => floor <= from,
            (Some(_), None) => false,
        };
        let points = self.points.range(from.unwrap_or(0)..).map(|(seq, prefix)| (*seq, *prefix)).collect();
        held.then_some(CarriedPoints { from, points })
    }

    /// Takes the command at `seq`, after which the prefix is `prefix`, whose prefix digest hashed `len` bytes.
    pub(crate) fn command(&mut self, seq: u64, prefix: B256, len: u64) {
        self.commands += 1;
        self.bytes = self.bytes.saturating_add(len);
        if self.commands >= POINT_COMMANDS || self.bytes >= POINT_BYTES {
            self.record(seq, prefix);
        }
    }

    /// Takes a checkpoint entry at `seq`, after which the prefix is `prefix`: a point.
    pub(crate) fn checkpoint(&mut self, seq: u64, prefix: B256) {
        self.record(seq, prefix);
    }

    /// The points of a checkpoint at `seq`, whose prefix is `prefix`, over `parent`: the parent's point, every point
    /// between, and its own. A parent at no point, one the log holds no entry for, takes the prefix `prefix_at` its
    /// seq gives.
    /// Error cases:
    /// - the points after the parent are not all held: the walk started after it, or retains no point that old
    /// - the parent is at no point and `prefix_at` gives no prefix at its seq
    pub(crate) fn of(
        &self,
        parent: CheckpointParent,
        seq: u64,
        prefix: B256,
        prefix_at: impl Fn(u64) -> Option<B256>,
    ) -> anyhow::Result<Vec<Point>> {
        let first = match parent.has_checkpoint {
            false => {
                ensure!(self.floor.is_none(), "the points from the log's start are not held");
                Point { seq: 0, prefix: B256::ZERO }
            }
            true => {
                ensure!(self.floor.is_none_or(|floor| floor <= parent.seq), "the parent's point is not held");
                let held = self.points.get(&parent.seq).copied().or_else(|| prefix_at(parent.seq));
                let prefix = held.ok_or_else(|| anyhow::anyhow!("no prefix at the parent's seq {}", parent.seq))?;
                Point { seq: parent.seq, prefix }
            }
        };
        ensure!(first.seq < seq || !parent.has_checkpoint, "a checkpoint's seq is not above its parent's");
        let start = if parent.has_checkpoint { parent.seq + 1 } else { 0 };
        let between = self.points.range(start..seq).map(|(seq, prefix)| Point { seq: *seq, prefix: *prefix });
        Ok(std::iter::once(first).chain(between).chain(std::iter::once(Point { seq, prefix })).collect())
    }

    /// `of`'s points' root (`root`).
    /// Error cases:
    /// - as `of`
    pub(crate) fn root(
        &self,
        parent: CheckpointParent,
        seq: u64,
        prefix: B256,
        prefix_at: impl Fn(u64) -> Option<B256>,
    ) -> anyhow::Result<B256> {
        Ok(root(&self.of(parent, seq, prefix, prefix_at)?))
    }

    /// Records a point at `seq`, evicting the oldest past the capacity, and starts the counter again.
    fn record(&mut self, seq: u64, prefix: B256) {
        self.points.insert(seq, prefix);
        if self.points.len() > self.capacity
            && let Some((evicted, _)) = self.points.pop_first()
        {
            self.floor = Some(evicted + 1);
        }
        (self.commands, self.bytes) = (0, 0);
    }
}

/// A point's leaf.
pub(crate) fn leaf(point: Point) -> B256 {
    let mut hash = Keccak256::new();
    hash.update(b"engine.checkpoint.point.v1");
    hash.update(point.seq.to_be_bytes());
    hash.update(point.prefix.0);
    B256::from(<[u8; 32]>::from(hash.finalize()))
}

/// The root over `points`, as the module states.
pub(crate) fn root(points: &[Point]) -> B256 {
    let mut level: Vec<B256> = points.iter().copied().map(leaf).collect();
    level.resize(points.len().next_power_of_two().max(1), B256::ZERO);
    while level.len() > 1 {
        level = level.chunks(2).map(|pair| node(pair[0], pair[1])).collect();
    }
    let mut hash = Keccak256::new();
    hash.update(b"engine.checkpoint.points.v1");
    hash.update((points.len() as u64).to_be_bytes());
    hash.update(level[0].0);
    B256::from(<[u8; 32]>::from(hash.finalize()))
}

/// An inner node over `left` and `right`.
fn node(left: B256, right: B256) -> B256 {
    let mut hash = Keccak256::new();
    hash.update(left.0);
    hash.update(right.0);
    B256::from(<[u8; 32]>::from(hash.finalize()))
}

#[cfg(test)]
mod tests;
