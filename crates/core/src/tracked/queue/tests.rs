use std::panic::{AssertUnwindSafe, catch_unwind};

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

/// Each entry is read at one place however many entries were taken from the front before it, an entry put back
/// at the place before the front's, and a first or last read of an empty queue at none.
#[test]
fn each_entry_is_read_at_its_own_place() {
    let mut queue: TrackedQueue<u32> = TrackedQueue::default();
    [1, 2, 3].into_iter().for_each(|entry| queue.push_back(entry));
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
    assert_eq!(*back.whole(), VecDeque::from([7, 8]));
}

/// What reading `queue` with `read` ends on, if anything.
fn ends<T>(queue: &mut TrackedQueue<T>, read: impl FnOnce(&mut TrackedQueue<T>)) -> Option<Missing> {
    let ended = catch_unwind(AssertUnwindSafe(|| read(queue))).err()?;
    Some(*ended.downcast::<Missing>().expect("a step that ends names what it lacks"))
}

/// A queue a witness gives in part holds its committed length, reads and changes the places given as a whole queue
/// would, and ends on a place left out; an insertion moves the places behind it, all of which it must hold.
#[test]
fn a_queue_given_in_part_holds_its_places_and_ends_on_one_left_out() {
    let mut queue = TrackedQueue::given(5, BTreeMap::from([(0, 10), (1, 11), (4, 14)]));
    assert_eq!((queue.len(), queue.front(), queue.back(), queue.get(5)), (5, Some(&10), Some(&14), None));
    assert_eq!(ends(&mut queue, |queue| _ = queue.get(2)), Some(Missing::Markout));
    assert_eq!(ends(&mut queue, |queue| _ = queue.partition_point(|entry| *entry < 12)), Some(Missing::Markout));
    assert_eq!(ends(&mut queue, |queue| queue.insert(3, 13)), Some(Missing::Markout));
    assert!(queue.left_out(2) && !queue.left_out(1) && !queue.left_out(5));
    assert_eq!((queue.pop_front(), queue.pop_front()), (Some(10), Some(11)));
    queue.push_front(11);
    queue.push_back(15);
    queue.insert(4, 16);
    let held: Vec<(usize, i32)> = queue.held().map(|(position, entry)| (position, *entry)).collect();
    assert_eq!(held, [(0, 11), (3, 14), (4, 16), (5, 15)]);
    assert_eq!((queue.len(), queue.held_at(1)), (6, None));
    assert_eq!(queue.pop_back(), Some(15));
    assert_eq!(ends(&mut queue, |queue| _ = queue.pop_front().zip(queue.pop_front())), Some(Missing::Markout));
    assert_eq!(ends(&mut queue, |queue| _ = queue.whole()), Some(Missing::Markout));
}
