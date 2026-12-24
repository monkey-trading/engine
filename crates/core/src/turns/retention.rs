//! Which mirrored sets the log keeps: those a turn that has yet to end can still draw from, and from `V71` the set
//! of the turn in effect and from `V72` those of refused turns.

use crate::engine::Engine;
use crate::merkle::Relaid;
use crate::protocol::ProtocolVersion;
use crate::turns::{DRAW_LEAD_MS, TURN_MS};

impl Engine {
    /// Whether the oldest set kept may still be drawn from: a turn draws from the set in effect at its
    /// deadline, `DRAW_LEAD_MS` before its boundary, and ends a turn after its boundary, so a turn
    /// that has yet to end has its deadline less than that long ago, and the oldest set is past
    /// drawing once the set after it took effect earlier still. The newest set always is.
    fn still_drawable(&self) -> bool {
        let mut sets = self.daily_turns.sets.values();
        let (Some(_), Some(next)) = (sets.next(), sets.next()) else { return true };
        next.effective_at > self.now.saturating_sub(DRAW_LEAD_MS + TURN_MS)
    }

    /// Drops each accepted assignment of a turn up to `turn`.
    pub(super) fn drop_assignments_through(&mut self, turn: u64) {
        let dropped: Vec<u64> = self.daily_turns.assigned.range(..=turn).map(|(turn, _)| *turn).collect();
        for turn in dropped {
            self.daily_turns.assigned.remove(&turn);
            self.record_relaid(Relaid::Assignment(turn));
        }
    }

    /// Forgets each set no turn that has yet to end can draw from, oldest first. From `V71` it keeps
    /// the set that drew the turn in effect, whatever its age, and still forgets the others: the
    /// schedule promotes in the last drawn turn from the set that drew it, even once its turn is over,
    /// so that set stays until a later turn supersedes the turn.
    /// From `V72` it keeps the sets of the refused turns too (`DailyTurns::refused`). From `V73` it
    /// counts from the block time the staking mirror has completed, when that is earlier than the
    /// sequenced time, since every schedule event stamped before it has been mirrored, and forgets
    /// nothing before the mirror records one: a lagging mirror keeps a set until its draws arrive. A set
    /// forgotten before one of these versions activated stays forgotten, so a promotion needing it is refused.
    pub(super) fn prune_sets(&mut self) {
        if self.protocol_version < ProtocolVersion::V71 {
            while !self.still_drawable() {
                if let Some((set, _)) = self.daily_turns.sets.pop_first() {
                    self.record_relaid(Relaid::RotationSet(set));
                }
            }
            return;
        }
        let reached = if self.protocol_version >= ProtocolVersion::V73 {
            let frontier = self.staking.as_ref().and_then(|staking| staking.completed_through);
            frontier.and_then(|frontier| frontier.time)
        } else {
            Some(self.now)
        };
        let Some(reached) = reached.map(|reached| reached.min(self.now)) else { return };
        let cutoff = reached.saturating_sub(DRAW_LEAD_MS + TURN_MS);
        let in_effect = self.daily_turns.in_effect.map(|in_effect| in_effect.set);
        let kept = |set: u32| Some(set) == in_effect || self.daily_turns.refused.values().any(|kept| *kept == set);
        let ids: Vec<u32> = self.daily_turns.sets.keys().copied().collect();
        for pair in ids.windows(2) {
            if self.daily_turns.sets[&pair[1]].effective_at <= cutoff && !kept(pair[0]) {
                self.daily_turns.sets.remove(&pair[0]);
                self.changed.relaid.insert(Relaid::RotationSet(pair[0]));
            }
        }
    }
}
