//! What proves a range against a checkpoint's points root (`Availability.bound`): the points' count, the tree under
//! the root's domain, the two endpoint points with their paths of siblings from the leaf up, and the paths of the
//! first point, the parent's, and the last, the checkpoint's own, over the tree `log::points::root` builds.

use engine_core::eip712::B256;
use sha3::{Digest, Keccak256};

use crate::availability::chain;
use crate::log::points::{Point, leaf};

/// The range a challenge naming point `index` of `count` points has: its own, or the last when `index` is past it.
pub(crate) fn range_index(index: usize, count: usize) -> usize {
    index.min(count.saturating_sub(2))
}

/// The bounds of the range from point `index` of `points`, or of the last range when `index` is past it.
/// Error cases:
/// - fewer than two points, which no checkpoint has
pub(crate) fn bounds(points: &[Point], index: usize) -> anyhow::Result<chain::Bounds> {
    anyhow::ensure!(points.len() >= 2, "a checkpoint has at least two points");
    let index = range_index(index, points.len());
    let siblings = |at: usize| path(points, at).into_iter().map(|node| node.0.into()).collect();
    Ok(chain::Bounds {
        count: points.len() as u64,
        tree: tree(points).0.into(),
        start: point(points[index]),
        startPath: siblings(index),
        end: point(points[index + 1]),
        endPath: siblings(index + 1),
        firstPath: siblings(0),
        lastPath: siblings(points.len() - 1),
    })
}

/// The tree over `points`' leaves, padded with zero words to a power of two.
pub(crate) fn tree(points: &[Point]) -> B256 {
    let mut level = leaves(points);
    while level.len() > 1 {
        level = up(&level);
    }
    level[0]
}

/// The siblings from point `index`'s leaf up.
pub(crate) fn path(points: &[Point], mut index: usize) -> Vec<B256> {
    let mut level = leaves(points);
    let mut siblings = Vec::new();
    while level.len() > 1 {
        siblings.push(level[index ^ 1]);
        level = up(&level);
        index >>= 1;
    }
    siblings
}

/// `point` as the contract takes it.
fn point(point: Point) -> chain::Point {
    chain::Point { seq: point.seq, prefix: point.prefix.0.into() }
}

/// The leaves, padded to a power of two.
fn leaves(points: &[Point]) -> Vec<B256> {
    let mut level: Vec<B256> = points.iter().copied().map(leaf).collect();
    level.resize(points.len().next_power_of_two().max(1), B256::ZERO);
    level
}

/// The level above `level`.
fn up(level: &[B256]) -> Vec<B256> {
    level
        .chunks(2)
        .map(|pair| {
            let mut hash = Keccak256::new();
            hash.update(pair[0].0);
            hash.update(pair[1].0);
            B256::from(<[u8; 32]>::from(hash.finalize()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::points::root;

    fn points(count: u64) -> Vec<Point> {
        (0..count).map(|seq| Point { seq: seq * 1000, prefix: B256::from([seq as u8 + 1; 32]) }).collect()
    }

    /// Folds `leaf` up `path` from `index`, as the contract does.
    fn fold(mut node: B256, path: &[B256], mut index: usize) -> B256 {
        for sibling in path {
            let (left, right) = if index & 1 == 0 { (node, *sibling) } else { (*sibling, node) };
            node = up(&[left, right])[0];
            index >>= 1;
        }
        node
    }

    #[test]
    fn each_paths_leaf_folds_to_the_tree_under_the_root() {
        for count in [2_u64, 3, 4, 5, 9] {
            let points = points(count);
            let tree = tree(&points);
            let mut hash = Keccak256::new();
            hash.update(b"engine.checkpoint.points.v1");
            hash.update(count.to_be_bytes());
            hash.update(tree.0);
            assert_eq!(B256::from(<[u8; 32]>::from(hash.finalize())), root(&points), "the root wraps the tree");
            for (index, point) in points.iter().enumerate() {
                assert_eq!(fold(leaf(*point), &path(&points, index), index), tree);
            }
        }
    }

    #[test]
    fn bounds_past_the_last_range_prove_the_last_range_and_both_ends() {
        let points = points(4);
        let past = bounds(&points, 3).unwrap();
        assert_eq!((past.count, past.start.seq, past.end.seq), (4, 2000, 3000), "the last range");
        assert_eq!(past.firstPath.len(), 2);
        let first: Vec<B256> = past.firstPath.iter().map(|node| B256::from(node.0)).collect();
        let last: Vec<B256> = past.lastPath.iter().map(|node| B256::from(node.0)).collect();
        assert_eq!(fold(leaf(points[0]), &first, 0), tree(&points), "the first point's path");
        assert_eq!(fold(leaf(points[3]), &last, 3), tree(&points), "the last point's path");
        let inside = bounds(&points, 1).unwrap();
        assert_eq!((inside.start.seq, inside.end.seq), (1000, 2000));
        assert!(bounds(&points[..1], 0).is_err(), "one point is no checkpoint's");
    }
}
