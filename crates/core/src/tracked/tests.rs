use super::*;

#[test]
fn every_change_is_recorded_and_reads_are_not() {
    let mut map: TrackedMap<u32, u32> = TrackedMap::default();
    map.insert(1, 10);
    *map.entry(2).or_default() += 1;
    let _ = map.get_mut(&3);
    assert_eq!(map.get(&1), Some(&10));
    assert_eq!(map.take_touched(), BTreeSet::from([1, 2, 3]));
    assert_eq!(map.get(&2), Some(&1));
    assert!(map.take_touched().is_empty());
    map.iter_mut().for_each(|(_, value)| *value += 1);
    assert_eq!(map.take_touched(), BTreeSet::from([1, 2]));
    assert_eq!(map.remove(&1), Some(11));
    assert_eq!(map.remove(&3), None);
    assert_eq!(*map, BTreeMap::from([(2, 2)]));
    assert_eq!(map.take_touched(), BTreeSet::from([1, 3]));
    assert!(map.take_touched().is_empty());
    assert_eq!(map.take_all(), BTreeMap::from([(2, 2)]));
    assert!(map.is_empty());
    assert_eq!(map.take_touched(), BTreeSet::from([2]));

    assert!(map.take_watched().is_empty(), "the second record starts at its first call");
    map.insert(4, 4);
    let _ = map.get_mut(&5);
    map.take_touched();
    assert_eq!(map.take_watched(), BTreeSet::from([4, 5]), "clearing the root's record keeps it");
    map.iter_mut().for_each(|_| ());
    assert_eq!(map.take_watched(), BTreeSet::from([4]));
    assert_eq!(map.remove(&4), Some(4));
    assert_eq!(map.take_watched(), BTreeSet::from([4]));
    assert!(map.take_watched().is_empty());

    let mut set: TrackedSet<String> = TrackedSet::default();
    assert!(set.insert("a".into()));
    assert!(!set.insert("a".into()));
    assert!(set.contains("a"));
    assert_eq!(set.take_touched(), BTreeSet::from(["a".to_owned()]));
}

#[test]
fn they_serialize_as_the_plain_collections() {
    let mut map: TrackedMap<u32, u32> = TrackedMap::default();
    map.insert(1, 10);
    let plain = BTreeMap::from([(1, 10)]);
    assert_eq!(serde_json::to_string(&map).unwrap(), serde_json::to_string(&plain).unwrap());
    let back: TrackedMap<u32, u32> = serde_json::from_str(r#"{"1":10}"#).unwrap();
    assert_eq!(*back, plain);

    let mut set: TrackedSet<String> = TrackedSet::default();
    set.insert("b".into());
    set.insert("a".into());
    assert_eq!(serde_json::to_string(&set).unwrap(), r#"["a","b"]"#);
}

/// Each read of a map with keys left out that would reach one ends with `Missing::Entries`; every other read sees the
/// entries given, and its length counts those left out.
#[test]
fn a_read_that_would_reach_a_key_left_out_ends_and_any_other_sees_the_entries_given() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    let map = || {
        let mut map: TrackedMap<u32, u32> = TrackedMap::from(BTreeMap::from([(1, 10), (5, 50)]));
        map.set_left_out(BTreeSet::from([3, 7]));
        map
    };
    let ends = |read: &dyn Fn(&mut TrackedMap<u32, u32>)| {
        let payload = catch_unwind(AssertUnwindSafe(|| read(&mut map()))).expect_err("the read ends");
        assert_eq!(payload.downcast_ref::<Missing>(), Some(&Missing::Entries));
    };
    ends(&|map| {
        let _ = map.get(&3);
    });
    ends(&|map| {
        let _ = map.contains_key(&7);
    });
    ends(&|map| {
        let _ = map.insert(3, 0);
    });
    ends(&|map| {
        let _ = map.remove(&7);
    });
    ends(&|map| {
        let _ = map.get_mut(&3);
    });
    ends(&|map| {
        let _ = map.iter();
    });
    ends(&|map| {
        let _ = map.keys();
    });
    ends(&|map| {
        let _ = map.range(2..4);
    });
    ends(&|map| {
        let _ = map.next_after(Some(&1));
    });
    ends(&|map| {
        let _ = map.next_after(Some(&5));
    });
    ends(&|map| {
        let _ = map.last_key_value();
    });
    ends(&|map| {
        let _ = map.take_all();
    });
    let map = map();
    assert_eq!(map.get(&1), Some(&10));
    assert_eq!(map.get(&2), None, "a key neither given nor left out is absent");
    assert_eq!(map.range(4..7).count(), 1);
    assert_eq!(map.next_after(None).map(|(key, _)| *key), Some(1), "the first key is given");
    assert_eq!(map.next_after(Some(&7)), None, "nothing past the last key left out");
    assert_eq!(map.first_key_value().map(|(key, _)| *key), Some(1));
    assert_eq!(map.len(), 4);
    assert_eq!(map.committed_keys(), [&1, &3, &5, &7]);
}
