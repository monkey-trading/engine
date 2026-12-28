use super::*;
use crate::merkle::keccak;

#[test]
fn every_entry_proves_against_the_root_its_appends_build_and_nothing_else_does() {
    for count in [1usize, 2, 3, 4, 5, 7, 8, 9, 16, 17, 33] {
        let leaves: Vec<B256> = (0..count).map(|n| keccak(&[&(n as u64).to_be_bytes()])).collect();
        let mut accumulator = Accumulator::default();
        leaves.iter().for_each(|leaf| accumulator.push(*leaf));
        assert_eq!(accumulator.len(), count as u64);
        for (index, leaf) in leaves.iter().enumerate() {
            let siblings = Accumulator::siblings(&leaves, index);
            assert!(accumulator.verify(index as u64, *leaf, &siblings), "{count}: entry {index}");
            assert!(!accumulator.verify(index as u64, B256::repeat_byte(7), &siblings), "{count}: another leaf");
            let elsewhere = (index + 1) % count;
            assert!(elsewhere == index || !accumulator.verify(elsewhere as u64, *leaf, &siblings), "{count}: moved");
            assert!(!accumulator.verify(index as u64, *leaf, &siblings[1..]), "{count}: a path cut short");
        }
        assert!(!accumulator.verify(count as u64, leaves[0], &Accumulator::siblings(&leaves, 0)), "past the end");
        // A place 2^32 on takes the same turns down the tree, so only the count refuses it.
        let aliased = (1u64 << DEPTH) + count as u64 - 1;
        let siblings = Accumulator::siblings(&leaves, count - 1);
        assert!(!accumulator.verify(aliased, leaves[count - 1], &siblings), "{count}: a place past the depth");
    }
}

#[test]
fn a_frontier_that_does_not_match_its_count_proves_nothing() {
    let leaves: Vec<B256> = (0..5u64).map(|n| keccak(&[&n.to_be_bytes()])).collect();
    let mut accumulator = Accumulator::default();
    leaves.iter().for_each(|leaf| accumulator.push(*leaf));
    let siblings = Accumulator::siblings(&leaves, 4);
    // A count of the same bit length is well formed, and its root is another.
    let recounted = Accumulator { count: 6, ..accumulator.clone() };
    assert!(recounted.well_formed() && !recounted.verify(4, leaves[4], &siblings));
    for forged in [
        Accumulator { count: 8, ..accumulator.clone() },
        Accumulator { count: 3, ..accumulator.clone() },
        Accumulator { count: 5, frontier: accumulator.frontier[..2].to_vec() },
        Accumulator { count: 5, frontier: [accumulator.frontier.clone(), vec![B256::ZERO]].concat() },
        Accumulator { count: CAPACITY + 1, frontier: vec![B256::ZERO; DEPTH + 1] },
    ] {
        assert!(!forged.well_formed(), "{forged:?}");
        assert!(!forged.verify(4, leaves[4], &siblings), "{forged:?}");
    }
    assert!(accumulator.verify(4, leaves[4], &siblings));
    let full = Accumulator { count: CAPACITY, frontier: vec![B256::ZERO; DEPTH] };
    assert!(full.well_formed() && full.is_full() && !accumulator.is_full());
}

#[test]
fn the_frontier_stays_one_hash_a_level_however_many_entries_it_holds() {
    let mut accumulator = Accumulator::default();
    assert!(accumulator.well_formed());
    for n in 0..1_000u64 {
        accumulator.push(keccak(&[&n.to_be_bytes()]));
        assert!(accumulator.well_formed(), "after {n}");
        assert_eq!(accumulator.frontier.len(), 64 - accumulator.len().leading_zeros() as usize);
    }
    assert_eq!(Accumulator::default().root(), {
        let mut empty = EMPTY;
        (0..DEPTH).for_each(|_| empty = node_hash(empty, empty));
        empty
    });
}
