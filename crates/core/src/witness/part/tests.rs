use std::collections::BTreeMap;

use super::*;
use crate::merkle::{SparseMerkleTree, keccak};

#[test]
fn a_whole_part_hashes_to_the_state_trees_root() {
    let leaves = leaves(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
    assert_eq!(whole(&leaves).hash(), oracle(&leaves).root());
}

#[test]
fn writes_into_a_part_give_the_whole_trees_root() {
    let mut leaves = leaves(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
    // Update 3, remove 4, insert 11.
    let (updated, removed, inserted) = (key(3), key(4), key(11));
    let mut part = part_of(&whole(&leaves), &[updated, removed, inserted]);
    assert_eq!(part.hash(), oracle(&leaves).root());
    part.write(&updated, Some(B256::repeat_byte(7))).unwrap();
    part.write(&removed, None).unwrap();
    part.write(&inserted, Some(B256::repeat_byte(9))).unwrap();
    leaves.insert(updated, B256::repeat_byte(7));
    leaves.remove(&removed);
    leaves.insert(inserted, B256::repeat_byte(9));
    assert_eq!(part.hash(), oracle(&leaves).root());
}

#[test]
fn a_hash_after_writes_taken_from_the_hashes_before_them_is_the_whole_hash() {
    let start = leaves(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    // Each case writes keys, a value or `None` for a removal: updates, removals that lift a sibling, inserts that
    // split a leaf, and writes that change nothing.
    let cases: [&[(u8, Option<u8>)]; 6] = [
        &[(3, Some(7))],
        &[(4, None)],
        &[(13, Some(9)), (14, Some(9))],
        &[(1, None), (2, None), (3, None)],
        &[(5, Some(5)), (40, None)],
        &[(6, Some(1)), (7, None), (41, Some(2)), (8, Some(3))],
    ];
    for writes in cases {
        let keys: Vec<B256> = writes.iter().map(|(n, _)| key(*n)).collect();
        let mut part = part_of(&whole(&start), &keys);
        let before = part.hashes();
        assert_eq!(before.hash(), part.hash());
        for (n, value) in writes {
            part.write(&key(*n), value.map(B256::repeat_byte)).unwrap();
        }
        let mut written = keys.clone();
        written.sort_unstable();
        assert_eq!(part.rehash(&before, &written), part.hash(), "{writes:?}");
    }
}

#[test]
fn a_part_decides_only_the_keys_on_its_paths() {
    let leaves = leaves(&[1, 2, 3, 4, 5, 6, 7, 8]);
    let part = part_of(&whole(&leaves), &[key(2), key(40)]);
    assert_eq!(part.get(&key(2)), Ok(Some(leaves[&key(2)])));
    assert_eq!(part.get(&key(40)), Ok(None), "an absent key's path ends at an empty subtree or another leaf");
    let off = (1..=8).map(key).find(|k| part.get(k).is_err()).expect("some key is off the paths");
    assert_eq!(part.get(&off), Err(OffPath(off)));
    assert_eq!(part.clone().write(&off, None), Err(OffPath(off)));
}

#[test]
fn a_lone_leaf_cannot_pass_as_an_opaque_subtree() {
    let leaves = leaves(&[1, 2, 3, 4, 5, 6, 7, 8]);
    let removed = key(1);
    let mut part = part_of(&whole(&leaves), &[removed]);
    let honest_root = part.hash();
    // Every leaf off the paths stays a leaf; one disguised as an opaque subtree hashes as a branch, so the part no
    // longer gives the parent root.
    fn disguise(node: &Part) -> Part {
        match node {
            Part::Leaf { key, value } => Part::Opaque { left: *key, right: *value },
            Part::Branch(left, right) => Part::Branch(Box::new(disguise(left)), Box::new(disguise(right))),
            other => other.clone(),
        }
    }
    let disguised = disguise(&part);
    assert_ne!(disguised, part, "the part holds leaves off the path");
    assert_ne!(disguised.hash(), honest_root);
    part.write(&removed, None).unwrap();
    let mut left = leaves.clone();
    left.remove(&removed);
    assert_eq!(part.hash(), oracle(&left).root());
}

#[test]
fn a_part_round_trips_through_its_encoding_and_refuses_a_truncated_one() {
    let part = part_of(&whole(&leaves(&[1, 2, 3, 4, 5])), &[key(2)]);
    let mut bytes = Vec::new();
    part.encode(&mut bytes);
    assert_eq!(Part::decode(&bytes, &mut 0), Some(part));
    assert_eq!(Part::decode(&bytes[..bytes.len() - 1], &mut 0), None);
    assert_eq!(Part::decode(&[9], &mut 0), None, "a tag that names no subtree");
}

// ── Helpers ──

fn key(n: u8) -> B256 {
    keccak(&[&[n]])
}

fn leaves(ns: &[u8]) -> BTreeMap<B256, B256> {
    ns.iter().map(|n| (key(*n), key(n.wrapping_add(100)))).collect()
}

fn oracle(leaves: &BTreeMap<B256, B256>) -> SparseMerkleTree {
    let mut tree = SparseMerkleTree::default();
    tree.update(leaves.iter().map(|(key, value)| (*key, Some(*value))).collect());
    tree
}

/// The whole tree over `leaves`.
fn whole(leaves: &BTreeMap<B256, B256>) -> Part {
    let leaves: Vec<(B256, B256)> = leaves.iter().map(|(key, value)| (*key, *value)).collect();
    build(&leaves, 0)
}

fn build(leaves: &[(B256, B256)], depth: usize) -> Part {
    match leaves {
        [] => Part::Empty,
        [(key, value)] => Part::Leaf { key: *key, value: *value },
        _ => {
            let split = leaves.partition_point(|(key, _)| !bit(key, depth));
            Part::Branch(Box::new(build(&leaves[..split], depth + 1)), Box::new(build(&leaves[split..], depth + 1)))
        }
    }
}

/// The part of `whole` on the paths to `keys`.
fn part_of(whole: &Part, keys: &[B256]) -> Part {
    let mut keys = keys.to_vec();
    keys.sort();
    cut(whole, &keys, 0)
}

fn cut(node: &Part, keys: &[B256], depth: usize) -> Part {
    match node {
        Part::Branch(left, right) if keys.is_empty() => Part::Opaque { left: left.hash(), right: right.hash() },
        Part::Branch(left, right) => {
            let split = keys.partition_point(|key| !bit(key, depth));
            Part::Branch(
                Box::new(cut(left, &keys[..split], depth + 1)),
                Box::new(cut(right, &keys[split..], depth + 1)),
            )
        }
        other => other.clone(),
    }
}
