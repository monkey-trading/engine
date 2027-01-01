//! The keys a micro-step's witness leaves out of a map whose keys the state names in full, as the remaining state names
//! every market's id (`witness`): a read that names one, walks past one or reads every entry ends the step with
//! `Missing::Entries`, as the live engine, which leaves out none, never does.

use std::borrow::Borrow;
use std::collections::BTreeSet;
use std::collections::btree_map::IterMut;
use std::ops::{Bound, RangeBounds};

use crate::tracked::{Missing, TrackedMap, missing};

impl<K: Ord, V> TrackedMap<K, V> {
    /// Sets the keys of the entries the state holds that a micro-step's witness leaves out.
    pub(crate) fn set_left_out(&mut self, keys: BTreeSet<K>) {
        self.left_out = keys;
    }

    /// The keys of the entries the state holds that a micro-step's witness left out.
    pub(crate) fn left_out(&self) -> &BTreeSet<K> {
        &self.left_out
    }

    /// Every entry given, for change, each key recorded for the root, as `iter_mut` hands them out, but neither read
    /// nor refused for the keys left out: for an index each entry derives from the others, which covers those given.
    pub(crate) fn given_mut(&mut self) -> IterMut<'_, K, V>
    where
        K: Clone,
    {
        self.touched.extend(self.map.keys().cloned());
        if let Some(watched) = &mut self.watched {
            watched.extend(self.map.keys().cloned());
        }
        self.map.iter_mut()
    }

    /// Every key the state holds, those given and those left out, in order: what the map's own record of its keys
    /// commits, read without recording a read.
    pub(crate) fn committed_keys(&self) -> Vec<&K> {
        let mut keys: Vec<&K> = self.map.keys().chain(&self.left_out).collect();
        keys.sort_unstable();
        keys
    }

    /// Ends the step if `key` is one the witness left out.
    pub(super) fn refuse_left_out<Q: Ord + ?Sized>(&self, key: &Q)
    where
        K: Borrow<Q>,
    {
        if self.left_out.contains(key) {
            missing(Missing::Entries);
        }
    }

    /// Ends the step if the witness left out any entry: a read of them all.
    pub(super) fn refuse_any_left_out(&self) {
        if !self.left_out.is_empty() {
            missing(Missing::Entries);
        }
    }

    /// Ends the step if the witness left out an entry in `range`: a read of every entry there.
    pub(super) fn refuse_left_out_in<T: Ord + ?Sized, R: RangeBounds<T>>(&self, range: &R)
    where
        K: Borrow<T>,
    {
        if self.left_out.range::<T, _>((range.start_bound(), range.end_bound())).next().is_some() {
            missing(Missing::Entries);
        }
    }

    /// Ends the step if the witness left out an entry in `range` before `found`, the first entry the map holds there:
    /// a read of the first entry, which would be the one left out.
    pub(super) fn refuse_left_out_before<T: Ord + ?Sized, R: RangeBounds<T>>(&self, found: Option<&K>, range: R)
    where
        K: Borrow<T>,
    {
        let first = self.left_out.range::<T, _>((range.start_bound(), range.end_bound())).next();
        if first.is_some_and(|left| found.is_none_or(|found| left < found)) {
            missing(Missing::Entries);
        }
    }

    /// Ends the step if the witness left out an entry in `range` after `found`, the last entry the map holds there: a
    /// read of the last entry, which would be the one left out.
    pub(super) fn refuse_left_out_after<T: Ord + ?Sized, R: RangeBounds<T>>(&self, found: Option<&K>, range: R)
    where
        K: Borrow<T>,
    {
        let last = self.left_out.range::<T, _>((range.start_bound(), range.end_bound())).next_back();
        if last.is_some_and(|left| found.is_none_or(|found| left > found)) {
            missing(Missing::Entries);
        }
    }

    /// Ends the step if the witness left out an entry after `cursor` and before `found`, the next the map holds after
    /// it: a walk's step, which would reach the one left out.
    pub(super) fn refuse_left_out_after_cursor(&self, cursor: Option<&K>, found: Option<&K>) {
        let after = (cursor.map_or(Bound::Unbounded, Bound::Excluded), Bound::Unbounded);
        let first = self.left_out.range::<K, _>(after).next();
        if first.is_some_and(|left| found.is_none_or(|found| left < found)) {
            missing(Missing::Entries);
        }
    }
}
