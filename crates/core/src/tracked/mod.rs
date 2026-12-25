//! Collections that record every key handed out for change, so the state root rehashes only those
//! entries. Reads go through `Deref` to the inner collection; there is no `DerefMut`, so every
//! change goes through a method here and is recorded. A map can keep a second record of the same
//! keys (`TrackedMap::take_watched`), which a derived index drains apart from the state root. While a micro-step
//! records them (`ReadLog`), the reads that name a key, walk the entries, count them or take the first or last are
//! recorded with how they read, through methods that stand before the inner collection's.

use std::borrow::Borrow;
use std::collections::btree_map::{Entry, IterMut};
use std::collections::{BTreeMap, BTreeSet, btree_map, btree_set};
use std::ops::{Bound, Deref, Index, RangeBounds};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::machine::ReadMode;

mod counted;
mod queue;
pub use queue::{Slot, TrackedQueue};

/// What a micro-step's witness left out that a unit read in place, the payload of the panic that ends the step with
/// no claim: an entry of a set it holds only part of, a market's trailing-stop peaks or a pending markout (`witness`).
/// The live engine holds every entry, so it never panics with one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Missing {
    Entries,
    Peaks(crate::types::MarketId),
    Markout,
}

/// Ends a step whose witness left out what a unit read.
pub(crate) fn missing(what: Missing) -> ! {
    std::panic::panic_any(what)
}

/// A `BTreeMap` that records the keys of entries handed out for change. It serializes as the map.
#[derive(Debug, Serialize, Deserialize)]
#[serde(transparent, bound(deserialize = "K: Deserialize<'de>, V: Deserialize<'de>"))]
pub struct TrackedMap<K: Ord, V> {
    map: BTreeMap<K, V>,
    #[serde(skip)]
    touched: BTreeSet<K>,
    /// The second record, once `take_watched` has started it.
    #[serde(skip)]
    watched: Option<BTreeSet<K>>,
    #[serde(skip)]
    reads: ReadLog,
    /// The entries a micro-step's witness leaves out, which its length counts (`witness`): zero but in a step.
    #[serde(skip)]
    missing: usize,
}

/// A `BTreeSet` that records the values inserted into it. It serializes as the set.
#[derive(Debug, Serialize, Deserialize)]
#[serde(transparent, bound(deserialize = "T: Deserialize<'de>"))]
pub struct TrackedSet<T: Ord> {
    set: BTreeSet<T>,
    #[serde(skip)]
    touched: BTreeSet<T>,
    #[serde(skip)]
    reads: ReadLog,
    /// The values a micro-step's witness leaves out, which its length counts (`witness`): zero but in a step.
    #[serde(skip)]
    missing: usize,
}

/// The reads of one collection, recorded only between `start` and `take`: each read's mode, the key it names,
/// encoded as JSON, and the entries it covers.
#[derive(Debug, Default)]
pub(crate) struct ReadLog {
    on: AtomicBool,
    reads: Mutex<Vec<(ReadMode, Option<String>, u64)>>,
}

impl<K: Ord, V> Default for TrackedMap<K, V> {
    /// An empty map.
    fn default() -> Self {
        Self { map: BTreeMap::new(), touched: BTreeSet::new(), watched: None, reads: ReadLog::default(), missing: 0 }
    }
}

impl<K: Ord, V> From<BTreeMap<K, V>> for TrackedMap<K, V> {
    /// The map, with nothing recorded, as a decoded map starts.
    fn from(map: BTreeMap<K, V>) -> Self {
        Self { map, ..Self::default() }
    }
}

impl<K: Ord, V> Deref for TrackedMap<K, V> {
    type Target = BTreeMap<K, V>;

    /// The map, read-only.
    fn deref(&self) -> &BTreeMap<K, V> {
        &self.map
    }
}

impl<T: Ord> Default for TrackedSet<T> {
    /// An empty set.
    fn default() -> Self {
        Self { set: BTreeSet::new(), touched: BTreeSet::new(), reads: ReadLog::default(), missing: 0 }
    }
}

impl<T: Ord> Deref for TrackedSet<T> {
    type Target = BTreeSet<T>;

    /// The set, read-only.
    fn deref(&self) -> &BTreeSet<T> {
        &self.set
    }
}

impl<K: Ord + Clone + Serialize, V> TrackedMap<K, V> {
    /// Removes an entry and records its key for deleting the committed leaf.
    pub fn remove(&mut self, key: &K) -> Option<V> {
        self.reads.record(ReadMode::Key, || key_of(key), 1);
        self.record(key);
        self.map.remove(key)
    }

    /// The entry at `key` for change, recording `key` whether or not it is present.
    pub fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        self.reads.record(ReadMode::Key, || key_of(key), 1);
        self.record(key);
        self.map.get_mut(key)
    }

    /// The entry at `key`, recording `key`.
    pub fn entry(&mut self, key: K) -> Entry<'_, K, V> {
        self.reads.record(ReadMode::Key, || key_of(&key), 1);
        self.record(&key);
        self.map.entry(key)
    }

    /// Inserts `value` at `key`, recording `key`.
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        self.reads.record(ReadMode::Key, || key_of(&key), 1);
        self.record(&key);
        self.map.insert(key, value)
    }

    /// Every entry for change, recording every key; for maps that stay small, such as markets.
    pub fn iter_mut(&mut self) -> IterMut<'_, K, V> {
        self.reads.record(ReadMode::Iteration, || None, self.map.len());
        self.require_whole();
        self.touched.extend(self.map.keys().cloned());
        if let Some(watched) = &mut self.watched {
            watched.extend(self.map.keys().cloned());
        }
        self.map.iter_mut()
    }

    /// Whether the map is empty, for `skip_serializing_if`.
    pub fn is_empty(&self) -> bool {
        self.reads.record(ReadMode::Len, || None, 0);
        self.map.is_empty() && self.missing == 0
    }

    /// Sets how many entries a micro-step's witness leaves out of the map, so its length is the committed one.
    pub(crate) fn set_missing(&mut self, missing: usize) {
        self.missing = missing;
    }

    /// How many entries a micro-step's witness left out of the map.
    pub(crate) fn missing(&self) -> usize {
        self.missing
    }

    /// Ends a step that changes every entry of a map its witness holds only part of.
    fn require_whole(&self) {
        if self.missing > 0 {
            missing(Missing::Entries);
        }
    }

    /// Removes and returns every entry, recording every key.
    pub fn take_all(&mut self) -> BTreeMap<K, V> {
        self.reads.record(ReadMode::Iteration, || None, self.map.len());
        self.require_whole();
        self.touched.extend(self.map.keys().cloned());
        if let Some(watched) = &mut self.watched {
            watched.extend(self.map.keys().cloned());
        }
        std::mem::take(&mut self.map)
    }

    /// Removes and returns the first entry, recording its key.
    pub fn pop_first(&mut self) -> Option<(K, V)> {
        let first = self.map.first_key_value().map(|(key, _)| key);
        self.reads.record(ReadMode::First, || first.and_then(key_of), 1);
        let (key, value) = self.map.pop_first()?;
        self.touched.insert(key.clone());
        if let Some(watched) = &mut self.watched {
            watched.insert(key.clone());
        }
        Some((key, value))
    }

    /// The keys recorded since the last call, clearing the record.
    pub(crate) fn take_touched(&mut self) -> BTreeSet<K> {
        std::mem::take(&mut self.touched)
    }

    /// The record of keys handed out for change, for a root that takes part of it or puts keys back.
    pub(crate) fn touched_mut(&mut self) -> &mut BTreeSet<K> {
        &mut self.touched
    }

    /// How many keys the record holds.
    pub(crate) fn touched_len(&self) -> usize {
        self.touched.len()
    }

    /// The keys handed out for change since the last call, which the state root's record does not
    /// clear, and empty on the first call, which starts the record.
    pub(crate) fn take_watched(&mut self) -> BTreeSet<K> {
        self.watched.replace(BTreeSet::new()).unwrap_or_default()
    }

    /// Records `key` in the state root's record and in the second one, once started.
    fn record(&mut self, key: &K) {
        self.touched.insert(key.clone());
        if let Some(watched) = &mut self.watched {
            watched.insert(key.clone());
        }
    }
}

impl<T: Ord + Clone + Serialize> TrackedSet<T> {
    /// Whether the set is empty, for omitting inactive protocol state from serialization.
    pub fn is_empty(&self) -> bool {
        self.reads.record(ReadMode::Len, || None, 0);
        self.set.is_empty() && self.missing == 0
    }

    /// How many values the set holds.
    pub fn len(&self) -> usize {
        self.reads.record(ReadMode::Len, || None, 0);
        self.set.len() + self.missing
    }

    /// Sets how many values a micro-step's witness leaves out of the set, so its length is the committed one.
    pub(crate) fn set_missing(&mut self, missing: usize) {
        self.missing = missing;
    }

    /// Inserts `value`, recording it; returns whether it was new.
    pub fn insert(&mut self, value: T) -> bool {
        self.reads.record(ReadMode::Key, || key_of(&value), 1);
        self.touched.insert(value.clone());
        self.set.insert(value)
    }

    /// The values recorded since the last call, clearing the record.
    pub(crate) fn take_touched(&mut self) -> BTreeSet<T> {
        std::mem::take(&mut self.touched)
    }

    /// The record of keys handed out for change, for a root that takes part of it or puts keys back.
    pub(crate) fn touched_mut(&mut self) -> &mut BTreeSet<T> {
        &mut self.touched
    }

    /// How many values the record holds.
    pub(crate) fn touched_len(&self) -> usize {
        self.touched.len()
    }
}

impl ReadLog {
    /// Records a read while the log is on.
    fn record(&self, mode: ReadMode, key: impl FnOnce() -> Option<String>, entries: usize) {
        if self.on.load(Ordering::Relaxed) {
            self.reads.lock().expect("a read log's holder never panics holding it").push((mode, key(), entries as u64));
        }
    }

    /// Starts recording, from no reads.
    pub(crate) fn start(&self) {
        self.reads.lock().expect("a read log's holder never panics holding it").clear();
        self.on.store(true, Ordering::Relaxed);
    }

    /// Whether the log records reads.
    pub(crate) fn recording(&self) -> bool {
        self.on.load(Ordering::Relaxed)
    }

    /// Stops or starts recording again, keeping what was recorded.
    pub(crate) fn set_recording(&self, on: bool) {
        self.on.store(on, Ordering::Relaxed);
    }

    /// Stops recording and returns what was recorded.
    pub(crate) fn take(&self) -> Vec<(ReadMode, Option<String>, u64)> {
        self.on.store(false, Ordering::Relaxed);
        std::mem::take(&mut *self.reads.lock().expect("a read log's holder never panics holding it"))
    }
}

impl<K: Ord + Serialize, V> TrackedMap<K, V> {
    /// The entry at `key`.
    pub fn get<Q: Ord + Serialize + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.reads.record(ReadMode::Key, || key_of(key), 1);
        self.map.get(key)
    }

    /// Whether the map holds `key`.
    pub fn contains_key<Q: Ord + Serialize + ?Sized>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.reads.record(ReadMode::Key, || key_of(key), 1);
        self.map.contains_key(key)
    }

    /// Every entry, in key order.
    pub fn iter(&self) -> btree_map::Iter<'_, K, V> {
        self.reads.record(ReadMode::Iteration, || None, self.map.len());
        self.map.iter()
    }

    /// Every key, in order.
    pub fn keys(&self) -> btree_map::Keys<'_, K, V> {
        self.reads.record(ReadMode::Iteration, || None, self.map.len());
        self.map.keys()
    }

    /// Every value, in key order.
    pub fn values(&self) -> btree_map::Values<'_, K, V> {
        self.reads.record(ReadMode::Iteration, || None, self.map.len());
        self.map.values()
    }

    /// The entries in `range`, in key order.
    pub fn range<T: Ord + ?Sized, R: RangeBounds<T>>(&self, range: R) -> btree_map::Range<'_, K, V>
    where
        K: Borrow<T>,
    {
        self.reads.record(ReadMode::Iteration, || None, self.map.len());
        self.map.range(range)
    }

    /// The entry with the least key after `cursor`, or the first with none: a walk's next member, recorded as an
    /// iteration over that entry alone, with its key.
    pub fn next_after(&self, cursor: Option<&K>) -> Option<(&K, &V)> {
        let next = self.map.range((cursor.map_or(Bound::Unbounded, Bound::Excluded), Bound::Unbounded)).next();
        self.reads.record(ReadMode::Iteration, || next.and_then(|(key, _)| key_of(key)), usize::from(next.is_some()));
        next
    }

    /// The first entry in `range`, a group of the map's keys: a walk's next member within the group, recorded as an
    /// iteration over that entry alone, with its key.
    pub(crate) fn first_in<T: Ord + ?Sized, R: RangeBounds<T>>(&self, range: R) -> Option<(&K, &V)>
    where
        K: Borrow<T>,
    {
        let next = self.map.range(range).next();
        self.reads.record(ReadMode::Iteration, || next.and_then(|(key, _)| key_of(key)), usize::from(next.is_some()));
        next
    }

    /// How many entries the map holds.
    pub fn len(&self) -> usize {
        self.reads.record(ReadMode::Len, || None, 0);
        self.map.len() + self.missing
    }

    /// The entry with the least key, recorded with that key.
    pub fn first_key_value(&self) -> Option<(&K, &V)> {
        let first = self.map.first_key_value();
        self.reads.record(ReadMode::First, || first.and_then(|(key, _)| key_of(key)), 1);
        first
    }

    /// The map's read log.
    pub(crate) fn read_log(&self) -> &ReadLog {
        &self.reads
    }
}

impl<K: Ord + Serialize + Borrow<Q>, Q: Ord + Serialize + ?Sized, V> Index<&Q> for TrackedMap<K, V> {
    type Output = V;

    /// The entry at `key`, which the map holds.
    fn index(&self, key: &Q) -> &V {
        self.get(key).expect("no entry found for key")
    }
}

impl<T: Ord + Serialize> TrackedSet<T> {
    /// Whether the set holds `value`.
    pub fn contains<Q: Ord + Serialize + ?Sized>(&self, value: &Q) -> bool
    where
        T: Borrow<Q>,
    {
        self.reads.record(ReadMode::Key, || key_of(value), 1);
        self.set.contains(value)
    }

    /// Every value, in order.
    pub fn iter(&self) -> btree_set::Iter<'_, T> {
        self.reads.record(ReadMode::Iteration, || None, self.set.len());
        self.set.iter()
    }

    /// The values in `range`, in order.
    pub fn range<Q: Ord + ?Sized, R: RangeBounds<Q>>(&self, range: R) -> btree_set::Range<'_, T>
    where
        T: Borrow<Q>,
    {
        self.reads.record(ReadMode::Iteration, || None, self.set.len());
        self.set.range(range)
    }

    /// The least value after `cursor`, or the first with none: a walk's next member, recorded as an iteration over
    /// that value alone, with its key.
    pub fn next_after(&self, cursor: Option<&T>) -> Option<&T> {
        let next = self.set.range((cursor.map_or(Bound::Unbounded, Bound::Excluded), Bound::Unbounded)).next();
        self.reads.record(ReadMode::Iteration, || next.and_then(key_of), usize::from(next.is_some()));
        next
    }

    /// The set's read log.
    pub(crate) fn read_log(&self) -> &ReadLog {
        &self.reads
    }
}

/// A key as the read log records it: its JSON encoding.
fn key_of<Q: Serialize + ?Sized>(key: &Q) -> Option<String> {
    serde_json::to_string(key).ok()
}

#[cfg(test)]
mod tests {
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
}
