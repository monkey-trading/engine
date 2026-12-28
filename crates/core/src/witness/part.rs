//! A part of the state tree (`merkle`): the leaves and branches on the paths to the keys a step reads or writes, with
//! every subtree off those paths given by what it holds. Its root is the state root, so a leaf read from it is a leaf
//! of that state and a key whose path ends at an empty subtree or another key's leaf is absent from it. A write changes
//! a leaf on the paths and rehashes them, which gives the root the whole tree would have after the same write.
//!
//! A subtree off the paths that holds one leaf is kept as that leaf, so removing its sibling lifts it as the whole tree
//! would. One that holds two or more is given by its two children's hashes and hashed as a branch, so a witness cannot
//! pass a lone leaf off as one: leaf and branch hashes are domain-separated, and a leaf hidden that way would be left
//! where removing its sibling should lift it.

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use crate::merkle::{EMPTY, bit, leaf_hash, node_hash};

/// One subtree of a part.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    Empty,
    /// A subtree off the paths holding two or more leaves, by its children's hashes.
    Opaque {
        left: B256,
        right: B256,
    },
    Leaf {
        key: B256,
        value: B256,
    },
    Branch(Box<Part>, Box<Part>),
}

/// The hash of each subtree of a part, shaped as the part was when they were taken (`Part::hashes`), so its hash after
/// writes takes again only the subtrees on the written paths (`Part::rehash`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Hashes {
    /// A subtree with no branch: empty, opaque or a leaf.
    Whole(B256),
    Branch {
        hash: B256,
        left: Box<Hashes>,
        right: Box<Hashes>,
    },
}

/// A key the part does not decide: its path reaches a subtree off the paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the witness's part of the state tree does not reach key {0}")]
pub struct OffPath(pub B256);

impl Part {
    /// The subtree's hash.
    pub fn hash(&self) -> B256 {
        match self {
            Part::Empty => EMPTY,
            Part::Opaque { left, right } => node_hash(*left, *right),
            Part::Leaf { key, value } => leaf_hash(*key, *value),
            Part::Branch(left, right) => node_hash(left.hash(), right.hash()),
        }
    }

    /// The subtree's hash with the hash of each subtree below it.
    pub(crate) fn hashes(&self) -> Hashes {
        match self {
            Part::Branch(left, right) => {
                let (left, right) = (left.hashes(), right.hashes());
                Hashes::Branch {
                    hash: node_hash(left.hash(), right.hash()),
                    left: Box::new(left),
                    right: Box::new(right),
                }
            }
            leafless => Hashes::Whole(leafless.hash()),
        }
    }

    /// The subtree's hash after writes to `written`, in increasing order, all of them since `before` was taken: each
    /// subtree no written key's path enters is as it was, so its hash is taken from `before`.
    pub(crate) fn rehash(&self, before: &Hashes, written: &[B256]) -> B256 {
        self.rehash_at(Some(before), written, 0)
    }

    /// `rehash` of a subtree `depth` bits down, with its hashes before the writes where it held a branch there.
    fn rehash_at(&self, before: Option<&Hashes>, written: &[B256], depth: usize) -> B256 {
        match (self, before) {
            (_, Some(before)) if written.is_empty() => before.hash(),
            (Part::Branch(left, right), before) => {
                let (before_left, before_right) = match before {
                    Some(Hashes::Branch { left, right, .. }) => (Some(&**left), Some(&**right)),
                    _ => (None, None),
                };
                // Keys in increasing order part at a branch into those that turn left and those that turn right.
                let turn = written.partition_point(|key| !bit(key, depth));
                let (to_left, to_right) = written.split_at(turn);
                node_hash(
                    left.rehash_at(before_left, to_left, depth + 1),
                    right.rehash_at(before_right, to_right, depth + 1),
                )
            }
            (leafless, _) => leafless.hash(),
        }
    }

    /// The value hash at `key`, or `None` where the part shows no leaf holds it.
    /// Error cases:
    /// - the path to `key` reaches a subtree off the part's paths
    pub fn get(&self, key: &B256) -> Result<Option<B256>, OffPath> {
        let (mut node, mut depth) = (self, 0);
        loop {
            match node {
                Part::Empty => return Ok(None),
                Part::Opaque { .. } => return Err(OffPath(*key)),
                Part::Leaf { key: held, value } => return Ok((held == key).then_some(*value)),
                Part::Branch(left, right) => {
                    node = if bit(key, depth) { right } else { left };
                    depth += 1;
                }
            }
        }
    }

    /// Writes `value` at `key`, or removes the leaf at `key` for `None`.
    /// Error cases:
    /// - the path to `key` reaches a subtree off the part's paths
    pub fn write(&mut self, key: &B256, value: Option<B256>) -> Result<(), OffPath> {
        self.write_at(key, value, 0)
    }

    /// `write` within the subtree at `depth` bits down the key's path.
    fn write_at(&mut self, key: &B256, value: Option<B256>, depth: usize) -> Result<(), OffPath> {
        match self {
            Part::Opaque { .. } => return Err(OffPath(*key)),
            Part::Empty => {
                if let Some(value) = value {
                    *self = Part::Leaf { key: *key, value };
                }
            }
            Part::Leaf { key: held, value: held_value } => {
                if held == key {
                    match value {
                        Some(value) => *held_value = value,
                        None => *self = Part::Empty,
                    }
                } else if let Some(value) = value {
                    let old = Part::Leaf { key: *held, value: *held_value };
                    let old_key = *held;
                    *self = split(old, old_key, Part::Leaf { key: *key, value }, *key, depth);
                }
            }
            Part::Branch(left, right) => {
                let child = if bit(key, depth) { &mut **right } else { &mut **left };
                child.write_at(key, value, depth + 1)?;
                // A branch left holding one leaf and nothing else is that leaf.
                let lifted = match (left.as_ref(), right.as_ref()) {
                    (Part::Empty, Part::Empty) => Some(Part::Empty),
                    (Part::Empty, leaf @ Part::Leaf { .. }) | (leaf @ Part::Leaf { .. }, Part::Empty) => {
                        Some(leaf.clone())
                    }
                    _ => None,
                };
                if let Some(lifted) = lifted {
                    *self = lifted;
                }
            }
        }
        Ok(())
    }

    /// The part as bytes: each subtree's tag, 0 empty, 1 opaque, 2 leaf, 3 branch, then what it holds, a branch's
    /// left subtree before its right.
    pub fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Part::Empty => out.push(0),
            Part::Opaque { left, right } => {
                out.push(1);
                out.extend_from_slice(left.as_slice());
                out.extend_from_slice(right.as_slice());
            }
            Part::Leaf { key, value } => {
                out.push(2);
                out.extend_from_slice(key.as_slice());
                out.extend_from_slice(value.as_slice());
            }
            Part::Branch(left, right) => {
                out.push(3);
                left.encode(out);
                right.encode(out);
            }
        }
    }

    /// The part `bytes` encode from `*at`, moving `at` past it, or `None` for bytes that encode no part.
    pub fn decode(bytes: &[u8], at: &mut usize) -> Option<Part> {
        Part::decode_at(bytes, at, 0)
    }

    /// `decode` of a subtree `depth` bits down, refusing one deeper than a key's 256 bits.
    fn decode_at(bytes: &[u8], at: &mut usize, depth: usize) -> Option<Part> {
        let tag = *bytes.get(*at)?;
        *at += 1;
        let mut take = || -> Option<B256> {
            let hash = B256::from_slice(bytes.get(*at..*at + 32)?);
            *at += 32;
            Some(hash)
        };
        Some(match tag {
            0 => Part::Empty,
            1 => {
                let left = take()?;
                Part::Opaque { left, right: take()? }
            }
            2 => {
                let key = take()?;
                Part::Leaf { key, value: take()? }
            }
            // A path is at most 256 branches deep.
            3 if depth < 256 => {
                let left = Part::decode_at(bytes, at, depth + 1)?;
                Part::Branch(Box::new(left), Box::new(Part::decode_at(bytes, at, depth + 1)?))
            }
            _ => return None,
        })
    }

    /// The leaves, branches and opaque subtrees the part holds.
    pub fn size(&self) -> (usize, usize, usize) {
        match self {
            Part::Empty => (0, 0, 0),
            Part::Opaque { .. } => (0, 0, 1),
            Part::Leaf { .. } => (1, 0, 0),
            Part::Branch(left, right) => {
                let (l, r) = (left.size(), right.size());
                (l.0 + r.0, l.1 + r.1 + 1, l.2 + r.2)
            }
        }
    }
}

impl Hashes {
    /// The subtree's hash.
    pub(crate) fn hash(&self) -> B256 {
        match self {
            Hashes::Whole(hash) | Hashes::Branch { hash, .. } => *hash,
        }
    }
}

/// The subtree holding two leaves whose keys part at or below `depth`.
fn split(a: Part, a_key: B256, b: Part, b_key: B256, depth: usize) -> Part {
    match (bit(&a_key, depth), bit(&b_key, depth)) {
        (false, true) => Part::Branch(Box::new(a), Box::new(b)),
        (true, false) => Part::Branch(Box::new(b), Box::new(a)),
        (false, false) => Part::Branch(Box::new(split(a, a_key, b, b_key, depth + 1)), Box::new(Part::Empty)),
        (true, true) => Part::Branch(Box::new(Part::Empty), Box::new(split(a, a_key, b, b_key, depth + 1))),
    }
}

#[cfg(test)]
mod tests;
