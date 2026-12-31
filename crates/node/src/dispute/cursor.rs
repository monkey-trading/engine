//! Which of the game's challenges a side reads at a poll. A side reads at the latest block the custody providers agree
//! on, which a reorganisation may still replace, putting another challenge at an id it read or taking one away. So a
//! challenge is read again at every poll until it is settled: final, at or below the challenge count the final block
//! holds, or past its first move, when no defence can open any more. The trading server's defender settles one only
//! past its first move (`past_first_move`), as a run that takes the key meanwhile must still open its reserved
//! defence. Each poll also reads up to a poll's worth of new challenges.

use std::ops::RangeInclusive;

/// A side's place in the game's challenges.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Cursor {
    /// Every challenge through it is settled.
    settled: u64,
    /// The highest challenge read.
    read: u64,
}

impl Cursor {
    /// The challenges a poll that finds `count` reads: each read before and not yet settled, then up to `new` more.
    pub(crate) fn due(&self, count: u64, new: u64) -> RangeInclusive<u64> {
        self.settled + 1..=count.min(self.read.saturating_add(new))
    }

    /// The challenges read before that a poll finding `count` no longer finds, which a reorganisation took away; the
    /// cursor then stands no further than `count`.
    pub(crate) fn gone(&mut self, count: u64) -> RangeInclusive<u64> {
        let gone = count + 1..=self.read;
        self.read = self.read.min(count);
        self.settled = self.settled.min(count);
        gone
    }

    /// Records challenge `id` read, `settled` when it is: only a run of settled challenges from the first one not yet
    /// settled moves the settled place, so a challenge after one still read again is read again too.
    pub(crate) fn read(&mut self, id: u64, settled: bool) {
        self.read = self.read.max(id);
        if settled && id == self.settled + 1 {
            self.settled = id;
        }
    }

    /// Whether every challenge through `count` has been read.
    pub(crate) fn caught_up(&self, count: u64) -> bool {
        self.read >= count
    }

    /// The highest challenge read.
    #[cfg(test)]
    pub(crate) fn last_read(&self) -> u64 {
        self.read
    }
}

/// Whether challenge `id`, opened at `opened_at`, is settled at a block of time `now` whose final block holds
/// `final_count` challenges, under a first move of `move_time`.
pub(crate) fn settled(id: u64, final_count: u64, first_move: (u64, u64), now: u64) -> bool {
    id <= final_count || past_first_move(first_move, now)
}

/// Whether a challenge opened at `opened_at`, under a first move of `move_time`, is past its first move at time `now`,
/// when no defence can open any more: a reader that may come to need a defence a final challenge can still open, as a
/// run that takes the key does, settles it only then.
pub(crate) fn past_first_move((opened_at, move_time): (u64, u64), now: u64) -> bool {
    now >= opened_at.saturating_add(move_time)
}

#[cfg(test)]
mod tests {
    use super::{Cursor, settled};

    #[test]
    fn a_challenge_is_read_again_until_it_is_settled() {
        let mut cursor = Cursor::default();
        assert_eq!(cursor.due(3, 64), 1..=3);
        cursor.read(1, true);
        cursor.read(2, false);
        cursor.read(3, true);
        assert_eq!(cursor.due(5, 64), 2..=5, "the unsettled second and every one after it, with the new ones");
        cursor.read(2, true);
        cursor.read(3, true);
        assert_eq!(cursor.due(5, 64), 4..=5);
        assert!(!cursor.caught_up(5));
    }

    #[test]
    fn new_challenges_are_read_a_poll_s_worth_at_a_time() {
        let mut cursor = Cursor::default();
        assert_eq!(cursor.due(200, 64), 1..=64);
        for id in 1..=64 {
            cursor.read(id, false);
        }
        assert_eq!(cursor.due(200, 64), 1..=128, "the 64 read again and 64 new");
    }

    #[test]
    fn challenges_a_reorganisation_took_are_gone() {
        let mut cursor = Cursor::default();
        for id in 1..=4 {
            cursor.read(id, id <= 2);
        }
        assert_eq!(cursor.gone(3), 4..=4);
        assert_eq!(cursor.due(3, 64), 3..=3);
        assert_eq!(cursor.gone(3).count(), 0);
        assert_eq!(cursor.gone(1), 2..=3);
        assert_eq!(cursor.due(1, 64).count(), 0, "nothing to read");
    }

    #[test]
    fn a_challenge_is_settled_once_final_or_past_its_first_move() {
        assert!(settled(3, 3, (1_000, 600), 1_000));
        assert!(!settled(4, 3, (1_000, 600), 1_599));
        assert!(settled(4, 3, (1_000, 600), 1_600));
    }
}
