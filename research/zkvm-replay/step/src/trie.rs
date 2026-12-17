//! A part of the engine's state tree (`crates/core/src/merkle/mod.rs`): the leaves and nodes on the
//! paths to the keys a command reads or writes, with the hash of every subtree off those paths. Its
//! root is the state root, so a leaf read from it is a leaf of that state. A write changes a leaf on
//! the paths and rehashes them, which gives the root the full tree would have after the same write.
//!
//! The hashing is the engine's: a leaf is `keccak256(0x00 || key || valueHash)`, a node
//! `keccak256(0x01 || left || right)`, an empty subtree zero, and a subtree holding one leaf hashes
//! to that leaf, so each leaf sits at the depth where its key parts from every other key. A subtree
//! off the paths that holds one leaf is kept as that leaf, so removing its sibling can lift it. A
//! subtree off the paths that holds two or more is given by its two children's hashes and hashed as
//! a node, so a witness cannot pass a lone leaf off as one: the node and leaf hashes are
//! domain-separated, and a leaf hidden that way would be left unlifted.

use sha3::{Digest, Keccak256};

pub type Hash = [u8; 32];

/// One subtree of the part.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    Empty,
    /// A subtree off the paths holding two or more leaves, by its children's hashes.
    Opaque {
        left: Hash,
        right: Hash,
    },
    Leaf {
        key: Hash,
        value: Hash,
    },
    Branch(Box<Node>, Box<Node>),
}

/// Why a read or write could not be answered from the part.
#[derive(Debug, PartialEq, Eq)]
pub struct OffPath;

fn bit(key: &Hash, depth: usize) -> usize {
    ((key[depth / 8] >> (7 - depth % 8)) & 1) as usize
}

fn keccak(parts: &[&[u8]]) -> Hash {
    let mut hasher = Keccak256::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().into()
}

pub fn leaf_hash(key: &Hash, value: &Hash) -> Hash {
    keccak(&[&[0x00], key, value])
}

pub fn node_hash(left: &Hash, right: &Hash) -> Hash {
    keccak(&[&[0x01], left, right])
}

impl Node {
    pub fn hash(&self) -> Hash {
        match self {
            Node::Empty => [0; 32],
            Node::Opaque { left, right } => node_hash(left, right),
            Node::Leaf { key, value } => leaf_hash(key, value),
            Node::Branch(left, right) => node_hash(&left.hash(), &right.hash()),
        }
    }

    /// The value hash at `key`, or `None` where the part shows no leaf holds it.
    pub fn get(&self, key: &Hash) -> Result<Option<Hash>, OffPath> {
        let mut node = self;
        let mut depth = 0;
        loop {
            match node {
                Node::Empty => return Ok(None),
                Node::Opaque { .. } => return Err(OffPath),
                Node::Leaf { key: held, value } => return Ok((held == key).then_some(*value)),
                Node::Branch(left, right) => {
                    node = if bit(key, depth) == 0 { left } else { right };
                    depth += 1;
                }
            }
        }
    }

    /// Writes `value` at `key`, or removes the leaf at `key` for `None`.
    pub fn write(&mut self, key: &Hash, value: Option<Hash>) -> Result<(), OffPath> {
        self.write_at(key, value, 0)
    }

    fn write_at(&mut self, key: &Hash, value: Option<Hash>, depth: usize) -> Result<(), OffPath> {
        match self {
            Node::Opaque { .. } => return Err(OffPath),
            Node::Empty => {
                if let Some(value) = value {
                    *self = Node::Leaf { key: *key, value };
                }
            }
            Node::Leaf { key: held, value: held_value } => {
                if held == key {
                    match value {
                        Some(value) => *held_value = value,
                        None => *self = Node::Empty,
                    }
                } else if let Some(value) = value {
                    let old = Node::Leaf { key: *held, value: *held_value };
                    *self = split(old, *held, Node::Leaf { key: *key, value }, *key, depth);
                }
            }
            Node::Branch(left, right) => {
                let child = if bit(key, depth) == 0 { &mut **left } else { &mut **right };
                child.write_at(key, value, depth + 1)?;
                // A branch left holding one leaf and nothing else is that leaf.
                let lifted = match (left.as_ref(), right.as_ref()) {
                    (Node::Empty, Node::Empty) => Some(Node::Empty),
                    (Node::Empty, leaf @ Node::Leaf { .. }) | (leaf @ Node::Leaf { .. }, Node::Empty) => {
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

    /// Builds the full tree over `leaves`, sorted by key with no key twice.
    pub fn build(leaves: &[(Hash, Hash)]) -> Node {
        build_at(leaves, 0)
    }

    /// The part of this full tree on the paths to `keys`, sorted with no key twice.
    pub fn part(&self, keys: &[Hash]) -> Node {
        self.part_at(keys, 0)
    }

    fn part_at(&self, keys: &[Hash], depth: usize) -> Node {
        match self {
            Node::Branch(left, right) if keys.is_empty() => Node::Opaque { left: left.hash(), right: right.hash() },
            Node::Branch(left, right) => {
                let split = keys.partition_point(|key| bit(key, depth) == 0);
                Node::Branch(
                    Box::new(left.part_at(&keys[..split], depth + 1)),
                    Box::new(right.part_at(&keys[split..], depth + 1)),
                )
            }
            other => other.clone(),
        }
    }

    /// How many leaves and nodes the part holds.
    pub fn size(&self) -> (usize, usize, usize) {
        match self {
            Node::Empty => (0, 0, 0),
            Node::Opaque { .. } => (0, 0, 1),
            Node::Leaf { .. } => (1, 0, 0),
            Node::Branch(left, right) => {
                let (l, r) = (left.size(), right.size());
                (l.0 + r.0, l.1 + r.1 + 1, l.2 + r.2)
            }
        }
    }

    /// The part as bytes: each subtree's tag, 0 empty, 1 opaque, 2 leaf, 3 branch, then its contents,
    /// a branch's left subtree before its right.
    pub fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Node::Empty => out.push(0),
            Node::Opaque { left, right } => {
                out.push(1);
                out.extend_from_slice(left);
                out.extend_from_slice(right);
            }
            Node::Leaf { key, value } => {
                out.push(2);
                out.extend_from_slice(key);
                out.extend_from_slice(value);
            }
            Node::Branch(left, right) => {
                out.push(3);
                left.encode(out);
                right.encode(out);
            }
        }
    }

    pub fn decode(bytes: &[u8], at: &mut usize) -> Node {
        let tag = bytes[*at];
        *at += 1;
        let take = |at: &mut usize| -> Hash {
            let hash: Hash = bytes[*at..*at + 32].try_into().expect("32 bytes");
            *at += 32;
            hash
        };
        match tag {
            0 => Node::Empty,
            1 => {
                let left = take(at);
                Node::Opaque { left, right: take(at) }
            }
            2 => {
                let key = take(at);
                Node::Leaf { key, value: take(at) }
            }
            3 => {
                let left = Node::decode(bytes, at);
                Node::Branch(Box::new(left), Box::new(Node::decode(bytes, at)))
            }
            other => panic!("tag {other} names no subtree"),
        }
    }
}

/// The subtree holding two leaves that part at or below `depth`.
fn split(a: Node, a_key: Hash, b: Node, b_key: Hash, depth: usize) -> Node {
    match (bit(&a_key, depth), bit(&b_key, depth)) {
        (0, 1) => Node::Branch(Box::new(a), Box::new(b)),
        (1, 0) => Node::Branch(Box::new(b), Box::new(a)),
        (0, 0) => Node::Branch(Box::new(split(a, a_key, b, b_key, depth + 1)), Box::new(Node::Empty)),
        _ => Node::Branch(Box::new(Node::Empty), Box::new(split(a, a_key, b, b_key, depth + 1))),
    }
}

fn build_at(leaves: &[(Hash, Hash)], depth: usize) -> Node {
    match leaves {
        [] => Node::Empty,
        [(key, value)] => Node::Leaf { key: *key, value: *value },
        _ => {
            let split = leaves.partition_point(|(key, _)| bit(key, depth) == 0);
            Node::Branch(
                Box::new(build_at(&leaves[..split], depth + 1)),
                Box::new(build_at(&leaves[split..], depth + 1)),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: u8) -> Hash {
        keccak(&[&[n]])
    }

    fn tree(ns: &[u8]) -> (Vec<(Hash, Hash)>, Node) {
        let mut leaves: Vec<(Hash, Hash)> = ns.iter().map(|n| (key(*n), key(n.wrapping_add(100)))).collect();
        leaves.sort();
        let node = Node::build(&leaves);
        (leaves, node)
    }

    #[test]
    fn writes_into_a_part_give_the_full_trees_root() {
        let (_, full) = tree(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        // Update 3, remove 4, insert 11.
        let mut keys = vec![key(3), key(4), key(11)];
        keys.sort();
        let mut part = full.part(&keys);
        assert_eq!(part.hash(), full.hash());
        part.write(&key(3), Some([7; 32])).unwrap();
        part.write(&key(4), None).unwrap();
        part.write(&key(11), Some([9; 32])).unwrap();
        let (mut leaves, _) = tree(&[1, 2, 3, 5, 6, 7, 8, 9, 10, 11]);
        for (k, v) in leaves.iter_mut() {
            if *k == key(3) {
                *v = [7; 32];
            }
            if *k == key(11) {
                *v = [9; 32];
            }
        }
        assert_eq!(part.hash(), Node::build(&leaves).hash());
    }

    #[test]
    fn a_lone_leaf_cannot_pass_as_an_opaque_subtree() {
        // A part for key 1 holds at least one leaf off its path (asserted below); removing key 1 must lift
        // whatever lone leaf it leaves, which the part can only do when it shows that leaf as a leaf.
        let (_, full) = tree(&[1, 2, 3, 4, 5, 6, 7, 8]);
        let removed = key(1);
        let mut part = full.part(&[removed]);
        let honest_root = full.hash();
        assert_eq!(part.hash(), honest_root);
        // Every leaf off the paths stays a leaf; an opaque subtree built from a leaf's key and value
        // hashes as a node, so it no longer gives the parent root.
        fn disguise(node: &Node) -> Node {
            match node {
                Node::Leaf { key, value } => Node::Opaque { left: *key, right: *value },
                Node::Branch(left, right) => Node::Branch(Box::new(disguise(left)), Box::new(disguise(right))),
                other => other.clone(),
            }
        }
        let disguised = disguise(&part);
        assert_ne!(disguised, part, "the part holds leaves off the path");
        assert_ne!(disguised.hash(), honest_root);
        part.write(&removed, None).unwrap();
        let (leaves, _) = tree(&[2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(part.hash(), Node::build(&leaves).hash());
    }

    #[test]
    fn a_part_round_trips_through_its_encoding() {
        let (_, full) = tree(&[1, 2, 3, 4, 5]);
        let part = full.part(&[key(2)]);
        let mut bytes = Vec::new();
        part.encode(&mut bytes);
        assert_eq!(Node::decode(&bytes, &mut 0), part);
    }
}
