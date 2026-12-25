//! A queue whose entries are each a leaf of the state root, such as the pending markouts, whose reads a micro-step
//! records as it does a map's (`ReadLog`), keyed by the entry's place in the queue. Changes go through `DerefMut`; the
//! queue's owner records them for the root.

use std::collections::VecDeque;
use std::collections::vec_deque::Iter;
use std::ops::{Deref, DerefMut, Index, IndexMut};

use serde::{Deserialize, Serialize};

use crate::machine::ReadMode;
use crate::tracked::{Missing, ReadLog, missing};

/// A `VecDeque` whose reads are recorded while a micro-step records them. It serializes as the queue.
#[derive(Debug, Serialize, Deserialize)]
#[serde(transparent, bound(deserialize = "T: Deserialize<'de>"))]
pub struct TrackedQueue<T> {
    queue: VecDeque<T>,
    #[serde(skip)]
    reads: ReadLog,
    /// The place of the entry at the front: the entries taken from the front since this queue was built or decoded,
    /// less those put back, so a read names each entry by one place however many entries a unit takes before it. A
    /// place tells a unit's reads apart; it is not the entry's leaf index, which the queue's owner keeps.
    #[serde(skip)]
    front_place: u64,
}

impl<T> Default for TrackedQueue<T> {
    /// An empty queue.
    fn default() -> Self {
        Self { queue: VecDeque::new(), reads: ReadLog::default(), front_place: 0 }
    }
}

impl<T> Deref for TrackedQueue<T> {
    type Target = VecDeque<T>;

    /// The queue, read-only.
    fn deref(&self) -> &VecDeque<T> {
        &self.queue
    }
}

impl<T> DerefMut for TrackedQueue<T> {
    /// The queue, for a change its owner records.
    fn deref_mut(&mut self) -> &mut VecDeque<T> {
        &mut self.queue
    }
}

/// An entry of a queue a micro-step's witness may leave out, keeping its place (`witness`).
pub trait Slot {
    /// Whether the witness left this place empty.
    fn elided(&self) -> bool;
}

/// Ends a step that reads a place its witness left empty.
fn held<T: Slot>(entry: Option<&T>) -> Option<&T> {
    if entry.is_some_and(Slot::elided) {
        missing(Missing::Markout);
    }
    entry
}

impl<T: Slot> TrackedQueue<T> {
    /// The entry at the front.
    pub fn front(&self) -> Option<&T> {
        self.record(ReadMode::First, (!self.queue.is_empty()).then_some(0));
        held(self.queue.front())
    }

    /// The entry at the back.
    pub fn back(&self) -> Option<&T> {
        self.record(ReadMode::Last, self.queue.len().checked_sub(1));
        held(self.queue.back())
    }

    /// The entry at `position`.
    pub fn get(&self, position: usize) -> Option<&T> {
        self.record(ReadMode::Key, Some(position));
        held(self.queue.get(position))
    }

    /// The entry at `position`, for change.
    pub fn get_mut(&mut self, position: usize) -> Option<&mut T> {
        self.record(ReadMode::Key, Some(position));
        held(self.queue.get(position));
        self.queue.get_mut(position)
    }

    /// Whether every place holds its entry, so a read of all of them reads no place a witness left empty.
    fn require_whole(&self) {
        if self.queue.iter().any(Slot::elided) {
            missing(Missing::Markout);
        }
    }

    /// How many entries the queue holds.
    pub fn len(&self) -> usize {
        self.reads.record(ReadMode::Len, || None, 0);
        self.queue.len()
    }

    /// Every entry, front to back.
    pub fn iter(&self) -> Iter<'_, T> {
        self.reads.record(ReadMode::Iteration, || None, self.queue.len());
        self.require_whole();
        self.queue.iter()
    }

    /// Takes the entry at the front.
    pub fn pop_front(&mut self) -> Option<T> {
        self.record(ReadMode::First, (!self.queue.is_empty()).then_some(0));
        held(self.queue.front());
        let taken = self.queue.pop_front()?;
        self.front_place = self.front_place.wrapping_add(1);
        Some(taken)
    }

    /// Takes the entry at the back.
    pub fn pop_back(&mut self) -> Option<T> {
        self.record(ReadMode::Last, self.queue.len().checked_sub(1));
        held(self.queue.back());
        self.queue.pop_back()
    }

    /// Where the first entry for which `pred` is false sits, the entries before it all true: a search that reads the
    /// queue.
    pub fn partition_point(&self, pred: impl FnMut(&T) -> bool) -> usize {
        self.reads.record(ReadMode::Iteration, || None, self.queue.len());
        self.require_whole();
        self.queue.partition_point(pred)
    }
}

impl<T> TrackedQueue<T> {
    /// A queue of `queue`'s entries, as a micro-step's witness gives them, its front at place 0.
    pub(crate) fn from_queue(queue: VecDeque<T>) -> Self {
        Self { queue, reads: ReadLog::default(), front_place: 0 }
    }

    /// Puts `entry` back at the front, the place before the front's.
    pub fn push_front(&mut self, entry: T) {
        self.queue.push_front(entry);
        self.front_place = self.front_place.wrapping_sub(1);
    }

    /// The queue's read log.
    pub(crate) fn read_log(&self) -> &ReadLog {
        &self.reads
    }

    /// Records a read in `mode` of the entry at `position` from the front, by its place; a first or last read of an
    /// empty queue names none.
    fn record(&self, mode: ReadMode, position: Option<usize>) {
        let place = |position: usize| self.front_place.wrapping_add(position as u64).to_string();
        self.reads.record(mode, || position.map(place), 1);
    }
}

impl<T: Slot> Index<usize> for TrackedQueue<T> {
    type Output = T;

    /// The entry at `position`, which the queue holds.
    fn index(&self, position: usize) -> &T {
        self.get(position).expect("a position in the queue")
    }
}

impl<T: Slot> IndexMut<usize> for TrackedQueue<T> {
    /// The entry at `position`, which the queue holds, for change.
    fn index_mut(&mut self, position: usize) -> &mut T {
        self.get_mut(position).expect("a position in the queue")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Slot for u32 {
        fn elided(&self) -> bool {
            false
        }
    }

    #[test]
    fn reads_are_recorded_by_mode_only_while_the_log_is_on() {
        let mut queue: TrackedQueue<u32> = TrackedQueue::default();
        queue.push_back(1);
        queue.push_back(2);
        assert_eq!(queue.front(), Some(&1));
        assert!(queue.read_log().take().is_empty(), "nothing is recorded with the log off");
        queue.read_log().start();
        assert_eq!((queue.front(), queue.get(1), queue.len()), (Some(&1), Some(&2), 2));
        assert_eq!(queue.pop_front(), Some(1));
        let modes: Vec<ReadMode> = queue.read_log().take().into_iter().map(|(mode, _, _)| mode).collect();
        assert_eq!(modes, [ReadMode::First, ReadMode::Key, ReadMode::Len, ReadMode::First]);
    }

    /// Each entry is read at one place however many entries were taken from the front before it, an entry put back
    /// at the place before the front's, and a first or last read of an empty queue at none.
    #[test]
    fn each_entry_is_read_at_its_own_place() {
        let mut queue: TrackedQueue<u32> = TrackedQueue::default();
        queue.extend([1, 2, 3]);
        queue.read_log().start();
        let taken = [queue.pop_front(), queue.pop_front()];
        assert_eq!(taken, [Some(1), Some(2)]);
        assert_eq!((queue.front(), queue.get(0), queue.back()), (Some(&3), Some(&3), Some(&3)));
        queue.push_front(2);
        assert_eq!(queue.front(), Some(&2));
        assert_eq!((queue.pop_back(), queue.pop_back()), (Some(3), Some(2)));
        assert_eq!((queue.front(), queue.back()), (None, None));
        let places: Vec<(ReadMode, Option<String>)> =
            queue.read_log().take().into_iter().map(|(mode, place, _)| (mode, place)).collect();
        let at = |mode, place: &str| (mode, Some(place.to_owned()));
        let expected = [
            at(ReadMode::First, "0"),
            at(ReadMode::First, "1"),
            at(ReadMode::First, "2"),
            at(ReadMode::Key, "2"),
            at(ReadMode::Last, "2"),
            at(ReadMode::First, "1"),
            at(ReadMode::Last, "2"),
            at(ReadMode::Last, "1"),
            (ReadMode::First, None),
            (ReadMode::Last, None),
        ];
        assert_eq!(places, expected);
    }

    #[test]
    fn it_serializes_as_the_plain_queue() {
        let mut queue: TrackedQueue<u32> = TrackedQueue::default();
        queue.push_back(7);
        assert_eq!(serde_json::to_string(&queue).unwrap(), "[7]");
        let back: TrackedQueue<u32> = serde_json::from_str("[7,8]").unwrap();
        assert_eq!(*back, VecDeque::from([7, 8]));
    }
}
