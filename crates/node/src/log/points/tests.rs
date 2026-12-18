use super::*;

/// A walk of `commands` commands from seq `first`, each of `len` bytes, its prefix the seq's bytes.
fn walk(points: &mut Points, seqs: std::ops::Range<u64>, len: u64) {
    for seq in seqs {
        points.command(seq, prefix(seq), len);
    }
}

fn prefix(seq: u64) -> B256 {
    let mut bytes = [0xab; 32];
    bytes[..8].copy_from_slice(&seq.to_be_bytes());
    B256::from(bytes)
}

fn parent(seq: u64) -> CheckpointParent {
    CheckpointParent { has_checkpoint: true, seq, root: B256::from([1; 32]) }
}

/// No prefix but the walk's points.
fn none(_: u64) -> Option<B256> {
    None
}

fn seqs(points: &[Point]) -> Vec<u64> {
    points.iter().map(|point| point.seq).collect()
}

#[test]
fn a_point_falls_after_every_thousandth_command() {
    let mut points = Points::from_start();
    walk(&mut points, 0..2_500, 100);
    let all = points.of(CheckpointParent::default(), 2_499, prefix(2_499), none).unwrap();
    assert_eq!(seqs(&all), [0, 999, 1_999, 2_499], "the start, two natural points and the checkpoint");
    assert_eq!(all[0].prefix, B256::ZERO, "no parent starts at the empty prefix");
    assert_eq!(all[1].prefix, prefix(999));
}

#[test]
fn a_point_falls_once_the_entries_reach_a_mebibyte() {
    let mut points = Points::from_start();
    walk(&mut points, 0..5, POINT_BYTES / 2);
    walk(&mut points, 5..6, POINT_BYTES * 3);
    walk(&mut points, 6..7, 1);
    let all = points.of(CheckpointParent::default(), 6, prefix(6), none).unwrap();
    assert_eq!(seqs(&all), [0, 1, 3, 5, 6], "every second half mebibyte, then one entry past a mebibyte alone");
}

#[test]
fn every_checkpoint_is_a_point_and_starts_the_counter_again() {
    let mut points = Points::from_start();
    walk(&mut points, 0..501, 10);
    points.checkpoint(500, prefix(500));
    walk(&mut points, 501..2_000, 10);
    let all = points.of(parent(500), 1_999, prefix(1_999), none).unwrap();
    assert_eq!(seqs(&all), [500, 1_500, 1_999], "the counter starts again at the checkpoint");
    assert_eq!(all[0].prefix, prefix(500));
}

/// A checkpoint over an older parent, as after a supersession, takes every point since that parent, the
/// superseded checkpoint's included.
#[test]
fn a_checkpoint_over_an_older_parent_takes_the_points_between() {
    let mut points = Points::from_start();
    walk(&mut points, 0..11, 10);
    points.checkpoint(10, prefix(10));
    walk(&mut points, 11..1_300, 10);
    points.checkpoint(1_299, prefix(1_299));
    walk(&mut points, 1_300..1_400, 10);
    let all = points.of(parent(10), 1_399, prefix(1_399), none).unwrap();
    assert_eq!(seqs(&all), [10, 1_010, 1_299, 1_399]);
    assert!(points.of(parent(11), 1_399, prefix(1_399), none).is_err(), "no point at a seq no checkpoint holds");
    let unheld = points.of(parent(11), 1_399, prefix(1_399), |seq| Some(prefix(seq))).unwrap();
    assert_eq!(seqs(&unheld), [11, 1_010, 1_299, 1_399], "a parent with no entry takes the prefix at its seq");
}

#[test]
fn a_walk_from_a_checkpoint_holds_no_point_before_it() {
    let mut points = Points::from_checkpoint(100, prefix(100));
    walk(&mut points, 101..200, 10);
    assert_eq!(seqs(&points.of(parent(100), 199, prefix(199), none).unwrap()), [100, 199]);
    assert!(points.of(parent(50), 199, prefix(199), none).is_err(), "a parent before the walk's start");
    assert!(points.of(CheckpointParent::default(), 199, prefix(199), none).is_err(), "the log's start");
}

#[test]
fn a_walk_past_its_capacity_holds_no_parent_it_evicted() {
    let mut points = Points::from_start();
    for seq in 0..Points::CAPACITY as u64 + 10 {
        points.checkpoint(seq, prefix(seq));
    }
    assert!(points.of(parent(5), 20, prefix(20), none).is_err(), "an evicted parent");
    assert!(points.of(parent(10), 20, prefix(20), none).is_ok(), "the oldest retained");
}

/// The root binds every point, their order and their count, as the module states it.
#[test]
fn the_root_is_the_padded_tree_under_the_count() {
    let keccak = |parts: &[&[u8]]| -> B256 {
        let mut hash = Keccak256::new();
        parts.iter().for_each(|part| hash.update(part));
        B256::from(<[u8; 32]>::from(hash.finalize()))
    };
    let point = |seq: u64| Point { seq, prefix: prefix(seq) };
    let leaf_of = |seq: u64| keccak(&[b"engine.checkpoint.point.v1", &seq.to_be_bytes(), &prefix(seq).0]);
    assert_eq!(leaf(point(7)), leaf_of(7));
    let three = root(&[point(1), point(2), point(3)]);
    let tree = keccak(&[&keccak(&[&leaf_of(1).0, &leaf_of(2).0]).0, &keccak(&[&leaf_of(3).0, &B256::ZERO.0]).0]);
    assert_eq!(three, keccak(&[b"engine.checkpoint.points.v1", &3u64.to_be_bytes(), &tree.0]));
    let two = root(&[point(1), point(2)]);
    let pair = keccak(&[&leaf_of(1).0, &leaf_of(2).0]);
    assert_eq!(two, keccak(&[b"engine.checkpoint.points.v1", &2u64.to_be_bytes(), &pair.0]));
    assert_ne!(root(&[point(2), point(1)]), two, "the order");
    assert_ne!(root(&[point(1), point(3)]), two, "each point");
}

/// A parent the log holds no entry for, whose prefix the walk kept when it passed it, is found however far past the
/// ring of recent prefixes the log has gone, with the points root the walk without the ring gives; one never kept
/// is refused as a prefix not held, not found at all once the ring has passed it.
#[test]
fn a_kept_prefix_serves_a_parent_that_is_no_point_past_the_ring() {
    use crate::log::PrefixRing;
    let beyond = PrefixRing::CAPACITY as u64 + 500;
    let anchor = 200;
    let mut ring = PrefixRing::default();
    let mut kept = Points::from_start();
    let mut unkept = Points::from_start();
    for seq in 1..=beyond + anchor {
        for points in [&mut kept, &mut unkept] {
            points.command(seq, prefix(seq), 10);
        }
        ring.record(seq, prefix(seq));
        if seq == anchor {
            kept.keep(seq, prefix(seq));
        }
    }
    let at = beyond + anchor;
    assert!(ring.prefix_at(anchor).is_none(), "the ring has passed the anchor");
    let found = kept.of(parent(anchor), at, prefix(at), |seq| ring.prefix_at(seq)).unwrap();
    assert_eq!(found[0], Point { seq: anchor, prefix: prefix(anchor) });
    // The prefix is the one a walk that still held the ring would have used, so the root is unchanged.
    let whole = PrefixRing::with_capacity(usize::MAX);
    let mut full = whole.clone();
    for seq in 1..=anchor {
        full.record(seq, prefix(seq));
    }
    let wide = unkept.of(parent(anchor), at, prefix(at), |seq| full.prefix_at(seq)).unwrap();
    assert_eq!(root(&found), root(&wide));
    let error = unkept.of(parent(anchor), at, prefix(at), |seq| ring.prefix_at(seq)).unwrap_err();
    assert!(error.is::<PrefixNotHeld>(), "{error:#}");
    // A kept prefix is no point: it adds none, and carried forward it serves a start from the cache too.
    assert_eq!(seqs(&found).iter().filter(|seq| **seq == anchor).count(), 1);
    assert_eq!(kept.points.len(), unkept.points.len());
    let carried = kept.carried(None).unwrap();
    assert_eq!(carried.kept, [(anchor, prefix(anchor))]);
    let resumed = Points::resumed(&carried);
    assert!(resumed.of(parent(anchor), at, prefix(at), |seq| ring.prefix_at(seq)).is_ok());
}
