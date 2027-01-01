//! An account's entries that each have a leaf of their own: its positions, bets, resting orders, open times and levels
//! (`merkle`). The live engine holds every one. A micro-step's engine holds those its witness gives and knows of the
//! rest only what the witness proves: the keys at which the account holds none, and for the positions, bets and orders
//! how many the witness left out, which the account's leaves count. A read that would need an entry left out ends the
//! step with `Missing::AccountEntry`, as the live engine, which leaves out none, never does.

use std::collections::btree_map::{self, Entry};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::RangeBounds;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::tracked::{Missing, missing};
use crate::types::AccountId;

/// Which of an account's entries a map holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    Position,
    Bet,
    Order,
    OpenTime,
    Levels,
    /// The account's pending markouts, which the queue holds by place and its count leaf counts.
    Markout,
}

#[cfg(test)]
thread_local! {
    /// Test-only: how many times this thread has asked a map what a witness left out of it (`Held::left`). A scan that
    /// asks every account whether a witness gave it in part shows here, so a test can hold a walk to the accounts it
    /// should read.
    pub(crate) static LEFT_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What a micro-step's witness left out of one of an account's maps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Left<K> {
    pub(crate) owner: AccountId,
    pub(crate) kind: EntryKind,
    /// How many entries the account holds that the witness left out, where the account's leaves count them.
    pub(crate) count: Option<usize>,
    /// The keys at which the witness proves the account holds no entry.
    pub(crate) absent: BTreeSet<K>,
    /// The record of a witness builder's trial, or `None` in a step. A trial gives the account whole. The record
    /// collects each read that would end a step whose witness gave the account in part (`witness::Builder::prove`).
    pub(crate) probe: Option<Probe>,
}

/// The reads that a witness builder's trial records.
///
/// The builder first runs a unit on a witness that gives every account whole. Each read that would end the step if the
/// witness gave the account in part is recorded here instead. The builder then gives each recorded entry in the
/// witness it returns. A clone shares the record, so every map of every account adds to one set.
#[derive(Clone, Debug, Default)]
pub(crate) struct Probe(Arc<Mutex<Record>>);

/// What a `Probe` holds: the reads recorded, and how many pauses are open, during which nothing is recorded.
#[derive(Debug, Default)]
struct Record {
    reads: BTreeSet<ProbedRead>,
    paused: u32,
}

/// One read that a trial records: the account, the kind of entry and the entry's key. A key of `None` means a read of
/// every entry of that kind. An account of `None` with a key is a query of an index built from the accounts, and the
/// key identifies the query's market (`Engine::require_decided`). An account of `None` with no key is a read of a
/// market's resting orders, which needs every account's orders.
pub(crate) type ProbedRead = (Option<AccountId>, EntryKind, Option<u64>);

impl PartialEq for Probe {
    /// Returns whether both values share one record.
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Probe {}

impl Probe {
    /// Adds one read to the record, in the form `ProbedRead` describes.
    pub(crate) fn record(&self, account: Option<AccountId>, kind: EntryKind, key: Option<u64>) {
        let mut record = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if record.paused == 0 {
            record.reads.insert((account, kind, key));
        }
    }

    /// Runs `work` with nothing recorded. It is for a trial's rebuild of the level and trail indexes. A trial gives
    /// every account whole. Recording its rebuild would record every account's levels and positions, most of which the
    /// unit does not read. A step's own rebuild reads only the levels its witness gives. It also reads their positions,
    /// which the witness gives beside them. The pause therefore leaves out no read that the step needs.
    pub(crate) fn paused<R>(&self, work: impl FnOnce() -> R) -> R {
        let shift = |by: i32| {
            let mut record = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            record.paused = record.paused.saturating_add_signed(by);
        };
        shift(1);
        let done = work();
        shift(-1);
        done
    }

    /// Returns every read recorded, in order.
    pub(crate) fn reads(&self) -> Vec<ProbedRead> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).reads.iter().copied().collect()
    }
}

/// One of an account's maps of entries. It serializes as the map of the entries it holds, which a map a witness left
/// entries out of has no encoding of: the step ends, as on any read of every entry.
#[derive(Clone, Debug, Deserialize)]
#[serde(transparent, bound(deserialize = "K: Deserialize<'de>, V: Deserialize<'de>"))]
pub struct Held<K: Ord, V> {
    map: BTreeMap<K, V>,
    #[serde(skip)]
    left: Option<Box<Left<K>>>,
}

impl<K: Ord, V> Default for Held<K, V> {
    /// No entries.
    fn default() -> Self {
        Self { map: BTreeMap::new(), left: None }
    }
}

impl<K: Ord + Serialize, V: Serialize> Serialize for Held<K, V> {
    /// The map of the entries held; one with entries left out ends the step, as a copy of it would hold only part.
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.refuse_copy();
        self.map.serialize(serializer)
    }
}

impl<K: Ord, V: PartialEq> PartialEq for Held<K, V> {
    /// Two maps holding the same entries; a comparison of one with entries left out ends the step.
    fn eq(&self, other: &Self) -> bool {
        self.refuse_copy();
        other.refuse_copy();
        self.map == other.map
    }
}

impl<K: Ord, V: Eq> Eq for Held<K, V> {}

impl<K: Ord, V> From<BTreeMap<K, V>> for Held<K, V> {
    /// Every entry of `map`.
    fn from(map: BTreeMap<K, V>) -> Self {
        Self { map, left: None }
    }
}

impl<K: Ord, V> FromIterator<(K, V)> for Held<K, V> {
    /// Every entry `entries` yields.
    fn from_iter<I: IntoIterator<Item = (K, V)>>(entries: I) -> Self {
        Self { map: entries.into_iter().collect(), left: None }
    }
}

impl<K: Ord + Copy + Into<u64>, V> Extend<(K, V)> for Held<K, V> {
    /// Inserts each of `entries`.
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, entries: I) {
        entries.into_iter().for_each(|(key, value)| drop(self.insert(key, value)));
    }
}

impl<K: Ord + Copy + Into<u64>, V> std::ops::Index<&K> for Held<K, V> {
    type Output = V;

    /// The entry at `key`, which the account holds.
    fn index(&self, key: &K) -> &V {
        self.get(key).expect("no entry found for key")
    }
}

impl<'a, K: Ord + Copy + Into<u64>, V> IntoIterator for &'a Held<K, V> {
    type Item = (&'a K, &'a V);
    type IntoIter = btree_map::Iter<'a, K, V>;

    /// Every entry, in key order.
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<K: Ord + Copy + Into<u64>, V> Held<K, V> {
    /// The entry at `key`.
    pub fn get(&self, key: &K) -> Option<&V> {
        self.decide(key);
        self.map.get(key)
    }

    /// The entry at `key`, for change.
    pub fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        self.decide(key);
        self.map.get_mut(key)
    }

    /// Whether the account holds an entry at `key`.
    pub fn contains_key(&self, key: &K) -> bool {
        self.decide(key);
        self.map.contains_key(key)
    }

    /// Puts `value` at `key`, returning the entry it replaces.
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        self.decide(&key);
        if let Some(left) = &mut self.left {
            left.absent.remove(&key);
        }
        self.map.insert(key, value)
    }

    /// Takes the entry at `key` away.
    pub fn remove(&mut self, key: &K) -> Option<V> {
        self.decide(key);
        let removed = self.map.remove(key);
        if let Some(left) = &mut self.left {
            left.absent.insert(*key);
        }
        removed
    }

    /// The entry at `key`, to fill or change.
    pub fn entry(&mut self, key: K) -> Entry<'_, K, V> {
        self.decide(&key);
        if let Some(left) = &mut self.left {
            left.absent.remove(&key);
        }
        self.map.entry(key)
    }

    /// Every entry, in key order.
    pub fn iter(&self) -> btree_map::Iter<'_, K, V> {
        self.whole_read();
        self.map.iter()
    }

    /// Every entry, in key order, for change.
    pub fn iter_mut(&mut self) -> btree_map::IterMut<'_, K, V> {
        self.whole_read();
        self.map.iter_mut()
    }

    /// Every key, in order.
    pub fn keys(&self) -> btree_map::Keys<'_, K, V> {
        self.whole_read();
        self.map.keys()
    }

    /// Every entry's value, in key order.
    pub fn values(&self) -> btree_map::Values<'_, K, V> {
        self.whole_read();
        self.map.values()
    }

    /// Every entry's value, in key order, for change.
    pub fn values_mut(&mut self) -> btree_map::ValuesMut<'_, K, V> {
        self.whole_read();
        self.map.values_mut()
    }

    /// The entries whose keys `range` holds, in key order.
    pub fn range<R: RangeBounds<K>>(&self, range: R) -> btree_map::Range<'_, K, V> {
        self.whole_read();
        self.map.range(range)
    }

    /// Takes every entry away.
    pub fn clear(&mut self) {
        self.whole_read();
        self.map.clear();
    }

    /// Keeps the entries `keep` holds to.
    pub fn retain(&mut self, keep: impl FnMut(&K, &mut V) -> bool) {
        self.whole_read();
        self.map.retain(keep);
    }

    /// How many entries the account holds: those given and, where its leaves count them, those left out.
    pub fn len(&self) -> usize {
        match &self.left {
            None => self.map.len(),
            Some(left) => self.map.len() + left.counted(),
        }
    }

    /// Whether the account holds no entry.
    pub fn is_empty(&self) -> bool {
        match &self.left {
            None => self.map.is_empty(),
            // A given entry answers the question without the count. A trial cannot take that shortcut. It gives every
            // entry, and a witness that gives the account in part may give none of them.
            Some(left) if left.probe.is_none() && !self.map.is_empty() => false,
            Some(left) => left.counted() == 0 && self.map.is_empty(),
        }
    }

    /// Every entry, as the map they make: a read of them all.
    pub fn whole(&self) -> &BTreeMap<K, V> {
        self.whole_read();
        &self.map
    }

    /// Ends the step if the account may hold an entry at `key` that the witness left out. On a trial, records every
    /// read of a key that the witness does not prove absent. A witness that gives the account in part gives an entry
    /// only when its unit reads the entry, so the trial records every such read.
    fn decide(&self, key: &K) {
        let Some(left) = &self.left else { return };
        if left.absent.contains(key) || (left.probe.is_none() && self.map.contains_key(key)) {
            return;
        }
        left.miss(Some((*key).into()));
    }

    /// Ends the step if the witness left out any entry. On a trial, records the read.
    fn whole_read(&self) {
        if let Some(left) = &self.left {
            left.miss(None);
        }
    }
}

impl<K> Left<K> {
    /// Returns how many entries the witness left out, which a read of every entry needs. Where the account's leaves
    /// do not count the entries, the step ends. A trial instead records the read and counts none left out.
    fn counted(&self) -> usize {
        self.count.unwrap_or_else(|| {
            self.miss(None);
            0
        })
    }

    /// Ends the step on a read of the entry at `key` that the witness left out, or of every entry when `key` is
    /// `None`. A trial gives the account whole, so it records the read and returns.
    fn miss(&self, key: Option<u64>) {
        match &self.probe {
            Some(probe) => probe.record(Some(self.owner), self.kind, key),
            None => missing(Missing::AccountEntry { account: self.owner, kind: self.kind, key }),
        }
    }
}

impl<K: Ord, V> Held<K, V> {
    /// Ends the step if the witness left out any entry, before an encoding or comparison of the whole map, which would
    /// take the entries given for every entry the account holds.
    fn refuse_copy(&self) {
        if let Some(left) = &self.left {
            left.miss(None);
        }
    }

    /// Returns the trial's record that this map's reads go to, or `None` outside a trial.
    pub(crate) fn probe(&self) -> Option<&Probe> {
        self.left.as_ref().and_then(|left| left.probe.as_ref())
    }

    /// The entries given, in key order, with no read: for an index each entry derives from, whose reads its own
    /// checks bound, and for the witness's own checks.
    pub(crate) fn given(&self) -> btree_map::Iter<'_, K, V> {
        self.map.iter()
    }

    /// Returns whether the map's entry at `key` is decided, with no read. It is decided when the witness gave the map
    /// whole, gave the entry, or proved that the account holds none there. A trial's map is whole.
    pub(crate) fn decided(&self, key: &K) -> bool {
        self.map.contains_key(key)
            || self.left.as_ref().is_none_or(|left| left.probe.is_some() || left.absent.contains(key))
    }

    /// The entry given at `key`, with no read: for the witness's own checks.
    pub(crate) fn given_get(&self, key: &K) -> Option<&V> {
        self.map.get(key)
    }

    /// Returns whether the map holds no entry, so that an empty map is left out of the encoding. A map that a witness
    /// left entries out of returns false, so its encoding reaches `Serialize`, which ends the step. A trial's map holds
    /// every entry, so its answer is the map's own.
    pub(crate) fn holds_none(&self) -> bool {
        self.map.is_empty() && self.left.as_ref().is_none_or(|left| left.probe.is_some())
    }

    /// Sets what a micro-step's witness left out.
    pub(crate) fn set_left(&mut self, left: Left<K>) {
        self.left = Some(Box::new(left));
    }

    /// What a micro-step's witness left out, if anything.
    pub(crate) fn left(&self) -> Option<&Left<K>> {
        #[cfg(test)]
        LEFT_READS.with(|reads| reads.set(reads.get() + 1));
        self.left.as_deref()
    }
}

#[cfg(test)]
mod tests;
