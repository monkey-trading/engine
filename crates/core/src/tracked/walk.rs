//! A walk's steps through a tracked map: each reads the next member alone, recorded with its key, so a micro-step's
//! witness gives that member and no other (`witness`).

use std::borrow::Borrow;
use std::ops::{Bound, RangeBounds};

use serde::Serialize;

use crate::machine::ReadMode;
use crate::tracked::{TrackedMap, key_of};

impl<K: Ord + Serialize, V> TrackedMap<K, V> {
    /// The entry with the least key after `cursor`, or the first with none: a walk's next member, recorded as an
    /// iteration over that entry alone, with its key.
    pub fn next_after(&self, cursor: Option<&K>) -> Option<(&K, &V)> {
        let next = self.map.range((cursor.map_or(Bound::Unbounded, Bound::Excluded), Bound::Unbounded)).next();
        self.reads.record(ReadMode::Iteration, || next.and_then(|(key, _)| key_of(key)), usize::from(next.is_some()));
        self.refuse_left_out_after_cursor(cursor, next.map(|(key, _)| key));
        next
    }

    /// The first entry in `range`, a group of the map's keys: a walk's next member within the group, recorded as an
    /// iteration over that entry alone, with its key.
    pub(crate) fn first_in<T: Ord + ?Sized, R: RangeBounds<T>>(&self, range: R) -> Option<(&K, &V)>
    where
        K: Borrow<T>,
    {
        let next = self.map.range::<T, _>((range.start_bound(), range.end_bound())).next();
        self.reads.record(ReadMode::Iteration, || next.and_then(|(key, _)| key_of(key)), usize::from(next.is_some()));
        self.refuse_left_out_before(next.map(|(key, _)| key), range);
        next
    }
}
