//! A queue whose entries are each a leaf of the state root, such as the pending markouts, whose reads a micro-step
//! records as it does a map's (`ReadLog`), keyed by position in the queue. Changes go through `DerefMut`; the queue's
//! owner records them for the root.

use std::collections::VecDeque;
use std::collections::vec_deque::Iter;
use std::ops::{Deref, DerefMut, Index, IndexMut};

use serde::{Deserialize, Serialize};

use crate::machine::ReadMode;
use crate::tracked::ReadLog;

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

impl<T> TrackedQueue<T> {
    /// The entry at the front.
    pub fn front(&self) -> Option<&T> {
        self.reads.record(ReadMode::First, || None, 1);
        self.queue.front()
    }

    /// The entry at the back.
    pub fn back(&self) -> Option<&T> {
        self.reads.record(ReadMode::Last, || None, 1);
        self.queue.back()
    }

    /// The entry at `position`.
    pub fn get(&self, position: usize) -> Option<&T> {
        self.reads.record(ReadMode::Key, || Some(position.to_string()), 1);
        self.queue.get(position)
    }

    /// The entry at `position`, for change.
    pub fn get_mut(&mut self, position: usize) -> Option<&mut T> {
        self.reads.record(ReadMode::Key, || Some(position.to_string()), 1);
        self.queue.get_mut(position)
    }

    /// How many entries the queue holds.
    pub fn len(&self) -> usize {
        self.reads.record(ReadMode::Len, || None, 0);
        self.queue.len()
    }

    /// Every entry, front to back.
    pub fn iter(&self) -> Iter<'_, T> {
        self.reads.record(ReadMode::Iteration, || None, self.queue.len());
        self.queue.iter()
    }

    /// Takes the entry at the front.
    pub fn pop_front(&mut self) -> Option<T> {
        self.reads.record(ReadMode::First, || None, 1);
        self.queue.pop_front()
    }

    /// Takes the entry at the back.
    pub fn pop_back(&mut self) -> Option<T> {
        self.reads.record(ReadMode::Last, || None, 1);
        self.queue.pop_back()
    }

    /// Where the first entry for which `pred` is false sits, the entries before it all true: a search that reads the
    /// queue.
    pub fn partition_point(&self, pred: impl FnMut(&T) -> bool) -> usize {
        self.reads.record(ReadMode::Iteration, || None, self.queue.len());
        self.queue.partition_point(pred)
    }

    /// The queue's read log.
    pub(crate) fn read_log(&self) -> &ReadLog {
        &self.reads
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
mod tests {
    use super::*;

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
