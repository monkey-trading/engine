use super::*;

#[test]
fn zero_subtrees_hash_as_the_specification_lists_them() {
    // The consensus specification's `zerohashes[1]` and `zerohashes[2]`.
    assert_eq!(hex::encode(ZERO_HASHES[1]), "f5a5fd42d16a20302798ef6ed309979b43003d2320d9f0e8ea9831a92759fb4b");
    assert_eq!(hex::encode(ZERO_HASHES[2]), "db56114e00fdd4c1f85c892bf35ac9a89289aaecb1ebd0a96cde606a748b5d71");
    assert_eq!(merkleize(Vec::new(), 1 << 40).unwrap(), ZERO_HASHES[40]);
}

#[test]
fn chunks_are_padded_to_the_type_limit_and_lists_mix_in_their_length() {
    let (a, b, c) = ([1u8; 32], [2u8; 32], [3u8; 32]);
    assert_eq!(merkleize(vec![a, b, c], 4).unwrap(), hash(&hash(&a, &b), &hash(&c, &[0; 32])));
    // The same chunks under a larger limit sit in a deeper tree.
    let deeper = hash(&hash(&hash(&a, &b), &hash(&c, &[0; 32])), &ZERO_HASHES[2]);
    assert_eq!(merkleize(vec![a, b, c], 8).unwrap(), deeper);
    assert!(merkleize(vec![a, b, c], 2).is_err());
    let mut length = [0u8; 32];
    length[0] = 3;
    assert_eq!(mix_in_length(deeper, 3), hash(&deeper, &length));
    // Five uint64s pack into two chunks; a list of them mixes in five.
    let bytes: Vec<u8> = (1u64..=5).flat_map(u64::to_le_bytes).collect();
    let packed = pack(&bytes);
    assert_eq!(packed.len(), 2);
    assert_eq!(packed[1][..8], 5u64.to_le_bytes());
    assert_eq!(packed[1][8..], [0u8; 24]);
    let expected = mix_in_length(merkleize(packed, 4).unwrap(), 5);
    assert_eq!(packed_list_root(&bytes, 8, 16).unwrap(), expected);
    assert!(packed_list_root(&bytes, 8, 4).is_err());
    assert!(packed_list_root(&bytes[..39], 8, 16).is_err());
}

#[test]
fn a_container_hashes_long_byte_vectors_as_their_own_trees() {
    // A 48-byte key is two chunks; the container's three fields fill a 4-leaf tree.
    let bytes: Vec<u8> = (0u8..48).chain([7u8; 8]).chain([9u8; 1]).collect();
    let key = merkleize(pack(&bytes[..48]), 2).unwrap();
    let expected = hash(&hash(&key, &pack(&bytes[48..56])[0]), &hash(&pack(&bytes[56..])[0], &[0; 32]));
    assert_eq!(container_root(&bytes, &[48, 8, 1]).unwrap(), expected);
    assert!(container_root(&bytes[1..], &[48, 8, 1]).is_err());
}

#[test]
fn every_leaf_has_a_branch_to_the_root_and_no_other_leaf_or_position_does() {
    let leaves: Vec<[u8; 32]> = (0u8..37).map(|i| [i; 32]).collect();
    let root = merkleize(leaves.clone(), 64).unwrap();
    for index in [0usize, 1, 13, 36, 37, 63] {
        let (branch_root, siblings) = branch(leaves.clone(), 6, index).unwrap();
        assert_eq!(branch_root, root);
        let leaf = leaves.get(index).copied().unwrap_or_default();
        let gindex = (1 << 6) | index;
        assert!(is_valid_merkle_branch(leaf, &siblings, gindex, root), "leaf {index}");
        assert!(!is_valid_merkle_branch([0xee; 32], &siblings, gindex, root), "forged leaf {index}");
        // Two zero padding subtrees are the same hash, so only a real leaf has a position of its own.
        if index < leaves.len() {
            assert!(!is_valid_merkle_branch(leaf, &siblings, gindex ^ 4, root), "moved leaf {index}");
        }
        let mut tampered = siblings.clone();
        tampered[5].0[0] ^= 1;
        assert!(!is_valid_merkle_branch(leaf, &tampered, gindex, root), "tampered branch {index}");
    }
    assert!(branch(leaves.clone(), 5, 0).is_err());
    assert!(branch(leaves, 6, 64).is_err());
}

#[test]
fn a_branch_is_valid_only_at_the_depth_of_its_generalized_index() {
    // As `SeedRelay` checks it: one sibling per bit below the index's leading one, no more and no fewer.
    let leaves: Vec<[u8; 32]> = (0u8..8).map(|i| [i; 32]).collect();
    let (root, siblings) = branch(leaves.clone(), 3, 5).unwrap();
    let gindex = (1 << 3) | 5;
    assert!(is_valid_merkle_branch(leaves[5], &siblings, gindex, root));
    // The same low bits under a deeper index name a node the branch does not reach.
    assert!(!is_valid_merkle_branch(leaves[5], &siblings, (1 << 4) | gindex, root));
    assert!(!is_valid_merkle_branch(leaves[5], &siblings, gindex >> 1, root));
    let longer: Vec<B256> = siblings.iter().copied().chain([B256::ZERO]).collect();
    assert!(!is_valid_merkle_branch(leaves[5], &longer, gindex, root));
    assert!(!is_valid_merkle_branch(leaves[5], &siblings, 0, root));
    // A branch one level deeper than the index, whose low bits name its own leaf, is refused for its length.
    let (deep_root, deep) = branch((0u8..16).map(|i| [i; 32]).collect(), 4, 13).unwrap();
    assert!(is_valid_merkle_branch([13; 32], &deep, (1 << 4) | 13, deep_root));
    assert!(!is_valid_merkle_branch([13; 32], &deep, 13, deep_root));
}

#[test]
fn a_progressive_tree_is_the_specifications_recursion() {
    // EIP-7916's definition, as written: the first `leaves` chunks beside the rest, four times wider.
    fn recursion(chunks: &[[u8; 32]], leaves: usize) -> [u8; 32] {
        if chunks.is_empty() {
            return [0; 32];
        }
        let (first, rest) = chunks.split_at(leaves.min(chunks.len()));
        hash(&merkleize(first.to_vec(), leaves as u64).unwrap(), &recursion(rest, leaves * 4))
    }
    let chunks: Vec<[u8; 32]> = (0u8..90).map(|i| [i; 32]).collect();
    for count in [0, 1, 2, 5, 6, 20, 21, 22, 46, 85, 86, 90] {
        assert_eq!(merkleize_progressive(&chunks[..count]).unwrap(), recursion(&chunks[..count], 1), "{count}");
    }
    let (a, b) = ([1u8; 32], [2u8; 32]);
    assert_eq!(merkleize_progressive(&[a]).unwrap(), hash(&a, &[0; 32]));
    let four = hash(&hash(&b, &[0; 32]), &ZERO_HASHES[1]);
    assert_eq!(merkleize_progressive(&[a, b]).unwrap(), hash(&a, &hash(&four, &[0; 32])));
}

#[test]
fn every_chunk_of_a_progressive_tree_has_a_branch_at_its_own_index_only() {
    let chunks: Vec<[u8; 32]> = (0u8..46).map(|i| [i ^ 0x5a; 32]).collect();
    for count in [1, 2, 5, 6, 21, 46] {
        let root = merkleize_progressive(&chunks[..count]).unwrap();
        for index in 0..count {
            let (branch_root, siblings) = progressive_branch(&chunks[..count], index).unwrap();
            assert_eq!(branch_root, root);
            let gindex = progressive_gindex(index);
            assert_eq!(siblings.len(), gindex.ilog2() as usize, "chunk {index} of {count}");
            assert!(is_valid_merkle_branch(chunks[index], &siblings, gindex, root), "chunk {index} of {count}");
            assert!(!is_valid_merkle_branch(chunks[index], &siblings, gindex ^ 1, root), "moved chunk {index}");
            assert!(!is_valid_merkle_branch([0xee; 32], &siblings, gindex, root), "forged chunk {index}");
        }
        assert!(progressive_branch(&chunks[..count], count).is_err());
    }
}

#[test]
fn progressive_lists_mix_in_their_length_and_refuse_partial_elements() {
    let bytes: Vec<u8> = (1u64..=5).flat_map(u64::to_le_bytes).collect();
    let expected = mix_in_length(merkleize_progressive(&pack(&bytes)).unwrap(), 5);
    assert_eq!(progressive_packed_root(&bytes, 8).unwrap(), expected);
    assert!(progressive_packed_root(&bytes[..39], 8).is_err());
    let element = |part: &[u8]| Ok(pack(part)[0]);
    let roots: Vec<[u8; 32]> = bytes.chunks(8).map(|part| pack(part)[0]).collect();
    let expected = mix_in_length(merkleize_progressive(&roots).unwrap(), 5);
    assert_eq!(progressive_element_root(&bytes, 8, element).unwrap(), expected);
    assert!(progressive_element_root(&bytes[..39], 8, element).is_err());
    assert_eq!(progressive_packed_root(&[], 8).unwrap(), mix_in_length([0; 32], 0));
}

#[test]
fn active_fields_set_one_bit_per_field_from_the_lowest() {
    let mut expected = [0u8; 32];
    expected[..5].fill(0xff);
    expected[5] = 0x3f;
    assert_eq!(active_fields(46), expected);
    assert_eq!(active_fields(12)[..2], [0xff, 0x0f]);
}

// ── Helpers ──

/// Chunk `index`'s generalized index in a progressive tree: the group it is in is the left child of
/// the node after one right step per group before it.
fn progressive_gindex(index: usize) -> usize {
    let (mut node, mut start, mut depth) = (1, 0, 0);
    while index >= start + (1 << depth) {
        start += 1 << depth;
        depth += 2;
        node = 2 * node + 1;
    }
    ((2 * node) << depth) + index - start
}
