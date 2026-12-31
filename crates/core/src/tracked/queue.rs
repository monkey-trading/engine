//! A queue whose entries are each a leaf of the state root, such as the pending markouts, whose reads a micro-step
//! records as it does a map's (`ReadLog`), keyed by the entry's place in the queue. Its owner records each change for
//! the root. Under a micro-step's witness it holds only the entries the witness gives, each at its place in a queue as
//! long as the committed one, so building it costs what the witness gives and not the queue's length; a read or change
//! of a place it leaves out ends the step (`Missing::Markout`).

use std::collections::{BTreeMap, VecDeque};
use std::ops::{Index, IndexMut};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::machine::ReadMode;
use crate::tracked::{Missing, ReadLog, missing};

/// A `VecDeque` whose reads are recorded while a micro-step records them. It serializes as the queue.
#[derive(Debug)]
pub struct TrackedQueue<T> {
    entries: Entries<T>,
    reads: ReadLog,
    /// The place of the entry at the front: the entries taken from the front since this queue was built or decoded,
    /// less those put back, so a read names each entry by one place however many entries a unit takes before it. A
    /// place tells a unit's reads apart; it is not the entry's leaf index, which the queue's owner keeps.
    front_place: u64,
}

/// The entries a queue holds.
#[derive(Debug)]
enum Entries<T> {
    /// Every entry, front first.
    Whole(VecDeque<T>),
    /// The entries a micro-step's witness gives.
    Given(Given<T>),
}

/// The entries a micro-step's witness gives of a queue of `len`, each by its place: its position from the front plus
/// `front`, which moves as entries leave and rejoin the front, so no entry's key moves but on an insertion ahead of it.
#[derive(Debug)]
struct Given<T> {
    at: BTreeMap<i64, T>,
    front: i64,
    len: usize,
}

impl<T> Given<T> {
    /// The place of the entry at `position`.
    fn place(&self, position: usize) -> i64 {
        self.front + position as i64
    }

    /// The entry at `position`, ending the step on a place the witness left out; `None` past the back.
    fn get(&self, position: usize) -> Option<&T> {
        (position < self.len).then(|| self.at.get(&self.place(position)).unwrap_or_else(|| missing(Missing::Markout)))
    }

    /// Whether every place holds its entry.
    fn whole(&self) -> bool {
        self.at.len() == self.len
    }
}

impl<T> Default for TrackedQueue<T> {
    /// An empty queue.
    fn default() -> Self {
        Self::from_queue(VecDeque::new())
    }
}

impl<T: Serialize> Serialize for TrackedQueue<T> {
    /// The queue; one that holds only what a witness gives has no encoding, and ends the step.
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.whole().serialize(serializer)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for TrackedQueue<T> {
    /// The queue, every entry held.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        VecDeque::deserialize(deserializer).map(Self::from_queue)
    }
}

impl<T> TrackedQueue<T> {
    /// A queue of `queue`'s entries, its front at place 0.
    pub(crate) fn from_queue(queue: VecDeque<T>) -> Self {
        Self { entries: Entries::Whole(queue), reads: ReadLog::default(), front_place: 0 }
    }

    /// A queue of `len` entries of which it holds those `given` names by position, as a micro-step's witness gives
    /// them; each position is below `len`, which the witness checks.
    pub(crate) fn given(len: usize, given: BTreeMap<usize, T>) -> Self {
        let at = given.into_iter().map(|(position, entry)| (position as i64, entry)).collect();
        Self { entries: Entries::Given(Given { at, front: 0, len }), reads: ReadLog::default(), front_place: 0 }
    }

    /// The entry at the front.
    pub fn front(&self) -> Option<&T> {
        self.record(ReadMode::First, (self.held_len() > 0).then_some(0));
        self.entry(0)
    }

    /// The entry at the back.
    pub fn back(&self) -> Option<&T> {
        let last = self.held_len().checked_sub(1);
        self.record(ReadMode::Last, last);
        last.and_then(|position| self.entry(position))
    }

    /// The entry at `position`.
    pub fn get(&self, position: usize) -> Option<&T> {
        self.record(ReadMode::Key, Some(position));
        self.entry(position)
    }

    /// The entry at `position`, for change.
    pub fn get_mut(&mut self, position: usize) -> Option<&mut T> {
        self.record(ReadMode::Key, Some(position));
        match &mut self.entries {
            Entries::Whole(queue) => queue.get_mut(position),
            Entries::Given(given) if position < given.len => {
                let place = given.place(position);
                Some(given.at.get_mut(&place).unwrap_or_else(|| missing(Missing::Markout)))
            }
            Entries::Given(_) => None,
        }
    }

    /// How many entries the queue holds.
    pub fn len(&self) -> usize {
        self.reads.record(ReadMode::Len, || None, 0);
        self.held_len()
    }

    /// Takes the entry at the front.
    pub fn pop_front(&mut self) -> Option<T> {
        self.record(ReadMode::First, (self.held_len() > 0).then_some(0));
        let taken = match &mut self.entries {
            Entries::Whole(queue) => queue.pop_front()?,
            Entries::Given(given) => {
                given.len = given.len.checked_sub(1)?;
                let taken = given.at.remove(&given.front).unwrap_or_else(|| missing(Missing::Markout));
                given.front += 1;
                taken
            }
        };
        self.front_place = self.front_place.wrapping_add(1);
        Some(taken)
    }

    /// Takes the entry at the back.
    pub fn pop_back(&mut self) -> Option<T> {
        self.record(ReadMode::Last, self.held_len().checked_sub(1));
        match &mut self.entries {
            Entries::Whole(queue) => queue.pop_back(),
            Entries::Given(given) => {
                given.len = given.len.checked_sub(1)?;
                let place = given.place(given.len);
                Some(given.at.remove(&place).unwrap_or_else(|| missing(Missing::Markout)))
            }
        }
    }

    /// Where the first entry for which `pred` is false sits, the entries before it all true: a search that reads the
    /// queue.
    pub fn partition_point(&self, mut pred: impl FnMut(&T) -> bool) -> usize {
        self.reads.record(ReadMode::Iteration, || None, self.held_len());
        match &self.entries {
            Entries::Whole(queue) => queue.partition_point(pred),
            Entries::Given(given) if given.whole() => given.at.values().take_while(|entry| pred(entry)).count(),
            Entries::Given(_) => missing(Missing::Markout),
        }
    }

    /// Puts `entry` back at the front, the place before the front's.
    pub fn push_front(&mut self, entry: T) {
        match &mut self.entries {
            Entries::Whole(queue) => queue.push_front(entry),
            Entries::Given(given) => {
                given.front -= 1;
                given.len += 1;
                given.at.insert(given.front, entry);
            }
        }
        self.front_place = self.front_place.wrapping_sub(1);
    }

    /// Adds `entry` at the back.
    pub fn push_back(&mut self, entry: T) {
        match &mut self.entries {
            Entries::Whole(queue) => queue.push_back(entry),
            Entries::Given(given) => {
                given.at.insert(given.place(given.len), entry);
                given.len += 1;
            }
        }
    }

    /// Puts `entry` at `position`, moving each entry from there on back a place, each of which a witness must give.
    pub fn insert(&mut self, position: usize, entry: T) {
        match &mut self.entries {
            Entries::Whole(queue) => queue.insert(position, entry),
            Entries::Given(given) => {
                assert!(position <= given.len, "a position in the queue or at its back");
                let from = given.place(position);
                if given.at.range(from..).count() != given.len - position {
                    missing(Missing::Markout);
                }
                let behind = given.at.split_off(&from);
                given.at.extend(behind.into_iter().map(|(place, moved)| (place + 1, moved)));
                given.at.insert(from, entry);
                given.len += 1;
            }
        }
    }

    /// Every entry, front first: the queue of a whole engine, which a witness's builder and a test read. One that
    /// holds only what a witness gives ends the step.
    pub fn whole(&self) -> &VecDeque<T> {
        match &self.entries {
            Entries::Whole(queue) => queue,
            Entries::Given(_) => missing(Missing::Markout),
        }
    }

    /// The entries the queue holds, each with its position, front first, unread: what an index derived from the queue
    /// and the root's keys take, which under a witness are the entries it gives.
    pub(crate) fn held(&self) -> Box<dyn Iterator<Item = (usize, &T)> + '_> {
        match &self.entries {
            Entries::Whole(queue) => Box::new(queue.iter().enumerate()),
            Entries::Given(given) => {
                Box::new(given.at.iter().map(|(place, entry)| ((place - given.front) as usize, entry)))
            }
        }
    }

    /// The entry at `position` if the queue holds it, unread and ending nothing.
    pub(crate) fn held_at(&self, position: usize) -> Option<&T> {
        match &self.entries {
            Entries::Whole(queue) => queue.get(position),
            Entries::Given(given) => given.at.get(&given.place(position)),
        }
    }

    /// Whether `position` is a place of the queue a witness left out.
    pub(crate) fn left_out(&self, position: usize) -> bool {
        match &self.entries {
            Entries::Whole(_) => false,
            Entries::Given(given) => position < given.len && !given.at.contains_key(&given.place(position)),
        }
    }

    /// The queue's read log.
    pub(crate) fn read_log(&self) -> &ReadLog {
        &self.reads
    }

    /// The queue's length, unread.
    fn held_len(&self) -> usize {
        match &self.entries {
            Entries::Whole(queue) => queue.len(),
            Entries::Given(given) => given.len,
        }
    }

    /// The entry at `position`, unread, ending the step on a place the witness left out.
    fn entry(&self, position: usize) -> Option<&T> {
        match &self.entries {
            Entries::Whole(queue) => queue.get(position),
            Entries::Given(given) => given.get(position),
        }
    }

    /// Records a read in `mode` of the entry at `position` from the front, by its place; a first or last read of an
    /// empty queue names none.
    fn record(&self, mode: ReadMode, position: Option<usize>) {
        let place = |position: usize| self.front_place.wrapping_add(position as u64).to_string();
        self.reads.record(mode, || position.map(place), 1);
    }
}

impl<T> Index<usize> for TrackedQueue<T> {
    type Output = T;

    /// The entry at `position`, which the queue holds.
    fn index(&self, position: usize) -> &T {
        self.get(position).expect("a position in the queue")
    }
}

impl<T> IndexMut<usize> for TrackedQueue<T> {
    /// The entry at `position`, which the queue holds, for change.
    fn index_mut(&mut self, position: usize) -> &mut T {
        self.get_mut(position).expect("a position in the queue")
    }
}

#[cfg(test)]
mod tests;
