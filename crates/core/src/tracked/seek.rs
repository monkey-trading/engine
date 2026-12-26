//! Seeks into a tracked map, and a tracked set's least value and removal, each recorded as the one entry it reads.

use std::borrow::Borrow;
use std::ops::RangeBounds;

use serde::Serialize;

use crate::machine::ReadMode;
use crate::tracked::{TrackedMap, TrackedSet, key_of};

impl<K: Ord + Serialize, V> TrackedMap<K, V> {
    /// The entry with the least key in `range`: a seek, recorded as an iteration over the one entry it reads, named by
    /// its key.
    pub fn first_in<T: Ord + ?Sized, R: RangeBounds<T>>(&self, range: R) -> Option<(&K, &V)>
    where
        K: Borrow<T>,
    {
        let found = self.map.range(range).next();
        self.reads.record(ReadMode::Iteration, || found.and_then(|(key, _)| key_of(key)), usize::from(found.is_some()));
        found
    }

    /// The entry with the greatest key in `range`: a seek, recorded as `first_in` records one.
    pub fn last_in<T: Ord + ?Sized, R: RangeBounds<T>>(&self, range: R) -> Option<(&K, &V)>
    where
        K: Borrow<T>,
    {
        let found = self.map.range(range).next_back();
        self.reads.record(ReadMode::Iteration, || found.and_then(|(key, _)| key_of(key)), usize::from(found.is_some()));
        found
    }
}

impl<T: Ord + Clone + Serialize> TrackedSet<T> {
    /// Removes `value`, recording it; returns whether it was present.
    pub fn remove(&mut self, value: &T) -> bool {
        self.reads.record(ReadMode::Key, || key_of(value), 1);
        self.touched.insert(value.clone());
        self.set.remove(value)
    }

    /// The least value, recorded with it.
    pub fn first(&self) -> Option<&T> {
        let first = self.set.first();
        self.reads.record(ReadMode::First, || first.and_then(key_of), 1);
        first
    }
}
