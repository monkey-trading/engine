//! An append-only keccak Merkle accumulator of fixed depth: a list a walk appends to one entry at a time and reads back
//! by position, committed by its root. It holds only its count and at most one hash a level, its frontier, so what
//! carries it across a command's units holds at most 32 hashes however many entries it holds, and an entry is proven by
//! the 32 hashes beside its path (`Accumulator::verify`). The binary payouts' and the financing charges' frontiers
//! carry a level's odd last node up, so the shape of an entry's path there turns on the count; this tree pads every
//! level to its depth, so every path has the same length and checks against the root alone.
//!
//! A MONKEY period close uses an accumulator to commit the weights it has weighed (`EmissionClose::weights`). The
//! engine holds the weights themselves (`Engine::emission_weights`). A micro-step's witness gives only the one weight
//! that its unit reads, with the 32 hashes beside its path (`witness::weight`).

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use crate::merkle::{EMPTY, node_hash};

/// The accumulator's depth: its tree has 2^32 places.
pub(crate) const DEPTH: usize = 32;
/// The most entries it holds, 2^32 - 1: a full tree's root would stand above the levels its frontier holds.
const CAPACITY: u64 = (1 << DEPTH) - 1;

/// An append-only list of at most `CAPACITY` leaf hashes, as its count and, for each level, the root of the last full
/// subtree there that is a left child.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Accumulator {
    count: u64,
    /// The frontier, one hash a level from the leaves up, as far as the highest level a full left subtree reaches.
    frontier: Vec<B256>,
}

impl Accumulator {
    /// How many entries it holds.
    pub(crate) fn len(&self) -> u64 {
        self.count
    }

    /// Whether it is one `push` builds: at most `CAPACITY` entries and one frontier hash for each bit of the count,
    /// from the lowest to the highest set, so its root reads only hashes it holds.
    pub(crate) fn well_formed(&self) -> bool {
        self.count <= CAPACITY && self.frontier.len() == (u64::BITS - self.count.leading_zeros()) as usize
    }

    /// Whether it holds `CAPACITY` entries, so that no `push` fits.
    pub(crate) fn is_full(&self) -> bool {
        self.count >= CAPACITY
    }

    /// Appends `leaf`.
    /// Panics on a full accumulator (`is_full`), which no walk of the accounts fills.
    pub(crate) fn push(&mut self, leaf: B256) {
        assert!(!self.is_full(), "an accumulator holds at most 2^32 - 1 entries");
        let (mut node, mut size) = (leaf, self.count);
        for level in 0..DEPTH {
            if size & 1 == 0 {
                if self.frontier.len() == level {
                    self.frontier.push(node);
                } else {
                    self.frontier[level] = node;
                }
                break;
            }
            node = node_hash(self.frontier[level], node);
            size >>= 1;
        }
        self.count += 1;
    }

    /// The root over the entries, empty places hashing as empty subtrees.
    /// Panics on one that is not well formed (`well_formed`).
    pub(crate) fn root(&self) -> B256 {
        let (mut node, mut empty) = (EMPTY, EMPTY);
        for level in 0..DEPTH {
            let full = (self.count >> level) & 1 == 1;
            node = if full { node_hash(self.frontier[level], node) } else { node_hash(node, empty) };
            empty = node_hash(empty, empty);
        }
        node
    }

    /// Whether `leaf` is the entry at `index`, by `siblings`, the hashes beside its path from the leaf up: never for
    /// an accumulator that is not well formed.
    pub(crate) fn verify(&self, index: u64, leaf: B256, siblings: &[B256]) -> bool {
        if !self.well_formed() || index >= self.count || siblings.len() != DEPTH {
            return false;
        }
        let top = siblings.iter().enumerate().fold(leaf, |node, (level, sibling)| {
            if (index >> level) & 1 == 1 { node_hash(*sibling, node) } else { node_hash(node, *sibling) }
        });
        top == self.root()
    }

    /// The hashes beside the path of the entry at `index` of the list `leaves`, as `verify` takes them.
    /// Panics on an index past the list, which callers never give.
    pub(crate) fn siblings(leaves: &[B256], index: usize) -> Vec<B256> {
        assert!(index < leaves.len(), "the entry is in the list");
        let (mut level, mut at, mut empty) = (leaves.to_vec(), index, EMPTY);
        let mut siblings = Vec::with_capacity(DEPTH);
        for _ in 0..DEPTH {
            siblings.push(level.get(at ^ 1).copied().unwrap_or(empty));
            level = level.chunks(2).map(|pair| node_hash(pair[0], pair.get(1).copied().unwrap_or(empty))).collect();
            empty = node_hash(empty, empty);
            at >>= 1;
        }
        siblings
    }
}

#[cfg(test)]
mod tests;
