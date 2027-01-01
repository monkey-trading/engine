//! A side's alerts on its own games.
//!
//! Critical `replay_move_failed` on the trading server, and `watch_replay_move_failed` on the watcher, pages while
//! there is still time to act in three cases. One of the side's moves came due unmade. The chain refused a move at two
//! reads in a row. Computing a move has failed for a quarter of a move's time (`failed`). The same alert pages when the
//! side's proof of the last step cannot finish within the game's proof window and session time (`Played::Unproved`). A
//! single refusal can come from a read that does not yet show the side's last move, as when that move's transaction
//! landed after its receipt was last waited for. The next read then shows the move, and nothing pages.
//!
//! Critical `replay_defence_lost` and `watch_replay_game_lost` page once a game when the game ended against the side,
//! whether or not its challenge has ended too, as when another caller times out a move it missed between two polls.

use std::collections::{BTreeMap, BTreeSet};

use crate::dispute::play::Played;

/// What a poll's play of one game means for its alert.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Alert {
    /// Raise it, for the reason given.
    Raise(String),
    /// End it: the side moved again.
    Resolve,
    /// Raise the game's lost alert, which nothing ends: the game ended against the side.
    Lost,
    /// Nothing to page or end.
    Quiet,
}

/// How long after its challenge opened a game first read as ended against a side, as after a restart, is still
/// reported: a week, past the longest a game can play.
pub(crate) const LOST_REACH: u64 = 7 * 24 * 3_600;

/// Whether a game of a challenge opened at `opened_at`, first read as ended at time `now`, is still reported if lost.
pub(crate) fn in_lost_reach(opened_at: u64, now: u64) -> bool {
    opened_at.saturating_add(LOST_REACH) > now
}

/// The games, by a key the side chooses, whose move alert is raised, those whose last play the chain refused, and those
/// whose loss is reported.
#[derive(Debug, Default)]
pub(crate) struct MoveAlerts {
    failing: BTreeSet<u64>,
    refused: BTreeSet<u64>,
    lost: BTreeSet<u64>,
    /// When each game's move first failed to be computed, while it still fails.
    erring: BTreeMap<u64, u64>,
}

impl MoveAlerts {
    /// What `played`, a poll's play of the game `key` names, means for its alert.
    pub(crate) fn record(&mut self, key: u64, played: &Played) -> Alert {
        self.erring.remove(&key);
        let why = match played {
            Played::Moved(..) => {
                self.refused.remove(&key);
                return if self.failing.remove(&key) { Alert::Resolve } else { Alert::Quiet };
            }
            Played::Waiting | Played::Over => {
                self.refused.remove(&key);
                return Alert::Quiet;
            }
            // A refusal pages only once a later read refuses the move again.
            Played::Refused(_, _) if self.refused.insert(key) => return Alert::Quiet,
            Played::Refused(what, why) => format!("the chain refused its {what}: {why}"),
            Played::Missed(what) => format!("its {what} came due unmade"),
            Played::Unproved(why) => format!("its proof of the last step cannot finish in time: {why}"),
            Played::Lost => return if self.lost.insert(key) { Alert::Lost } else { Alert::Quiet },
        };
        if self.failing.insert(key) { Alert::Raise(why) } else { Alert::Quiet }
    }

    /// What a poll at time `now` that could not compute the move of the game `key` names, for the reason `why`, means
    /// for its alert: raised once the failures have run `patience` seconds without a play between them.
    pub(crate) fn failed(&mut self, key: u64, now: u64, patience: u64, why: String) -> Alert {
        let since = *self.erring.entry(key).or_insert(now);
        if now.saturating_sub(since) >= patience && self.failing.insert(key) { Alert::Raise(why) } else { Alert::Quiet }
    }

    /// Stops watching the game `key` names; whether its alert was raised.
    pub(crate) fn forget(&mut self, key: u64) -> bool {
        self.refused.remove(&key);
        self.lost.remove(&key);
        self.erring.remove(&key);
        self.failing.remove(&key)
    }

    /// Whether the alert of the game `key` names is raised.
    #[cfg(test)]
    pub(crate) fn raised(&self, key: u64) -> bool {
        self.failing.contains(&key)
    }

    /// Returns how many games' `watch_replay_move_failed` alerts are raised.
    pub(crate) fn failing(&self) -> usize {
        self.failing.len()
    }

    /// Whether the loss of the game `key` names is reported.
    #[cfg(test)]
    pub(crate) fn reported_lost(&self, key: u64) -> bool {
        self.lost.contains(&key)
    }
}

#[cfg(test)]
mod tests {
    use super::{Alert, LOST_REACH, MoveAlerts, in_lost_reach};
    use crate::dispute::play::Played;

    #[test]
    fn a_game_found_ended_is_reported_only_within_a_week_of_its_challenge() {
        assert!(in_lost_reach(1_000, 1_000));
        assert!(in_lost_reach(1_000, 1_000 + LOST_REACH - 1));
        assert!(!in_lost_reach(1_000, 1_000 + LOST_REACH), "a loss from long ago, read again at a start");
    }

    fn refused() -> Played {
        Played::Refused("post", "reverted".to_owned())
    }

    #[test]
    fn a_refusal_a_later_read_shows_made_pages_nothing() {
        let mut alerts = MoveAlerts::default();
        assert_eq!(alerts.record(1, &refused()), Alert::Quiet);
        assert_eq!(alerts.record(1, &Played::Waiting), Alert::Quiet);
        assert_eq!(alerts.record(1, &refused()), Alert::Quiet, "a refusal after a read that showed the move");
        assert!(!alerts.raised(1));
    }

    #[test]
    fn a_refusal_repeated_pages_once_and_the_next_move_ends_it() {
        let mut alerts = MoveAlerts::default();
        assert_eq!(alerts.record(1, &refused()), Alert::Quiet);
        assert!(matches!(alerts.record(1, &refused()), Alert::Raise(why) if why.contains("refused its post")));
        assert_eq!(alerts.failing(), 1, "the raised game counts against the watcher's dispute check");
        assert_eq!(alerts.record(1, &refused()), Alert::Quiet, "raised once");
        assert_eq!(alerts.record(1, &Played::Moved("post", 9)), Alert::Resolve);
        assert_eq!(alerts.failing(), 0);
    }

    #[test]
    fn a_move_that_cannot_be_computed_pages_once_it_has_failed_for_its_patience() {
        let mut alerts = MoveAlerts::default();
        assert_eq!(alerts.failed(4, 1_000, 450, "a replay failed".to_owned()), Alert::Quiet);
        assert_eq!(alerts.failed(4, 1_449, 450, "a replay failed".to_owned()), Alert::Quiet);
        assert!(matches!(alerts.failed(4, 1_450, 450, "a replay failed".to_owned()), Alert::Raise(_)));
        assert_eq!(alerts.failed(4, 1_460, 450, "a replay failed".to_owned()), Alert::Quiet, "raised once");
        assert_eq!(alerts.record(4, &Played::Moved("post", 9)), Alert::Resolve);
        assert_eq!(alerts.failed(4, 2_000, 450, "a replay failed".to_owned()), Alert::Quiet, "counted afresh");
    }

    #[test]
    fn a_game_lost_pages_at_once() {
        let mut alerts = MoveAlerts::default();
        assert_eq!(alerts.record(3, &Played::Lost), Alert::Lost);
        assert_eq!(alerts.record(3, &Played::Lost), Alert::Quiet, "reported once");
        assert!(!alerts.raised(3), "no move alert to end");
    }

    #[test]
    fn a_proof_that_cannot_finish_pages_at_once_and_the_next_move_ends_it() {
        let mut alerts = MoveAlerts::default();
        let late = Played::Unproved("the window closes in 60 s".to_owned());
        assert!(matches!(alerts.record(5, &late), Alert::Raise(why) if why.contains("cannot finish in time")));
        assert_eq!(alerts.record(5, &late), Alert::Quiet, "raised once");
        assert_eq!(alerts.record(5, &Played::Moved("open session", 9)), Alert::Resolve);
    }

    #[test]
    fn a_missed_move_pages_at_once() {
        let mut alerts = MoveAlerts::default();
        assert!(matches!(alerts.record(2, &Played::Missed("open")), Alert::Raise(why) if why.contains("its open")));
        assert!(alerts.forget(2));
    }
}
