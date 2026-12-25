//! A map's reads of one group of its entries that the state counts elsewhere, and a map built from a decoded one.

use std::borrow::Borrow;
use std::collections::{BTreeMap, btree_map};
use std::ops::RangeBounds;

use serde::Serialize;

use crate::machine::ReadMode;
use crate::tracked::{TrackedMap, key_of};

impl<K: Ord, V> From<BTreeMap<K, V>> for TrackedMap<K, V> {
    /// The map, with nothing recorded, as a decoded map starts.
    fn from(map: BTreeMap<K, V>) -> Self {
        Self { map, ..Self::default() }
    }
}

impl<K: Ord + Serialize, V> TrackedMap<K, V> {
    /// The entries in `range`, a group of the map the state counts elsewhere as `entries`, recorded as an iteration of
    /// that many under `group`, the group's own key, and not of the whole map.
    pub(crate) fn counted_range<T: Ord + ?Sized, R: RangeBounds<T>, G: Serialize + ?Sized>(
        &self,
        group: &G,
        entries: u64,
        range: R,
    ) -> btree_map::Range<'_, K, V>
    where
        K: Borrow<T>,
    {
        self.reads.record(ReadMode::Iteration, || key_of(group), usize::try_from(entries).unwrap_or(usize::MAX));
        self.map.range(range)
    }
}
