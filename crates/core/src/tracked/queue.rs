//! A queue whose entries are each a leaf of the state root, such as the pending markouts, whose reads a micro-step
//! records as it does a map's (`ReadLog`), keyed by position in the queue. Changes go through `DerefMut`; the queue's
//! owner records them for the root.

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
}

impl<T> Default for TrackedQueue<T> {
    /// An empty queue.
    fn default() -> Self {
        Self { queue: VecDeque::new(), reads: ReadLog::default() }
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
        self.reads.record(ReadMode::First, || None, 1);
        held(self.queue.front())
    }

    /// The entry at the back.
    pub fn back(&self) -> Option<&T> {
        self.reads.record(ReadMode::Last, || None, 1);
        held(self.queue.back())
    }

    /// The entry at `position`.
    pub fn get(&self, position: usize) -> Option<&T> {
        self.reads.record(ReadMode::Key, || Some(position.to_string()), 1);
        held(self.queue.get(position))
    }

    /// The entry at `position`, for change.
    pub fn get_mut(&mut self, position: usize) -> Option<&mut T> {
        self.reads.record(ReadMode::Key, || Some(position.to_string()), 1);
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
        self.reads.record(ReadMode::First, || None, 1);
        held(self.queue.front());
        self.queue.pop_front()
    }

    /// Takes the entry at the back.
    pub fn pop_back(&mut self) -> Option<T> {
        self.reads.record(ReadMode::Last, || None, 1);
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
    /// A queue of `queue`'s entries, as a micro-step's witness gives them.
    pub(crate) fn from_queue(queue: VecDeque<T>) -> Self {
        Self { queue, reads: ReadLog::default() }
    }

    /// The queue's read log.
    pub(crate) fn read_log(&self) -> &ReadLog {
        &self.reads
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

    #[test]
    fn it_serializes_as_the_plain_queue() {
        let mut queue: TrackedQueue<u32> = TrackedQueue::default();
        queue.push_back(7);
        assert_eq!(serde_json::to_string(&queue).unwrap(), "[7]");
        let back: TrackedQueue<u32> = serde_json::from_str("[7,8]").unwrap();
        assert_eq!(*back, VecDeque::from([7, 8]));
    }
}
