//! The part of a committed version on the paths to a set of keys, for a micro-step's witness (`witness::Part`).

use alloy_primitives::B256;

use crate::merkle::bit;
use crate::merkle::tree::arena::{Arena, Node, NodeRef};
use crate::merkle::tree::{StateTree, Version};
use crate::witness::Part;

impl StateTree {
    /// The part of `version` on the paths to `keys`: every leaf and branch on them, each leaf off them as itself and
    /// each branch off them by its two children's hashes.
    pub fn part(&self, version: &Version, keys: &[B256]) -> Part {
        let mut keys = keys.to_vec();
        keys.sort_unstable();
        keys.dedup();
        self.arena.part(version.root, &keys, 0)
    }
}

impl Arena {
    /// The part of the subtree `node` at `depth` on the paths to `keys`, sorted with none twice.
    fn part(&self, node: NodeRef, keys: &[B256], depth: usize) -> Part {
        match node.node() {
            Node::Empty => Part::Empty,
            Node::Leaf(index) => {
                let leaf = self.leaf(index);
                Part::Leaf { key: leaf.key, value: leaf.value_hash }
            }
            Node::Branch(index) => {
                let [left, right] = self.branch(index).children;
                if keys.is_empty() {
                    return Part::Opaque { left: self.hash_of(left), right: self.hash_of(right) };
                }
                let split = keys.partition_point(|key| !bit(key, depth));
                Part::Branch(
                    Box::new(self.part(left, &keys[..split], depth + 1)),
                    Box::new(self.part(right, &keys[split..], depth + 1)),
                )
            }
        }
    }
}
