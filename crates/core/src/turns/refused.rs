//! Why a turn is refused: at its mirror, a key no set gave notice of or a turn already over; and when it comes due,
//! once the log records the operator's ML-DSA-65 key id (`V108`), a turn naming another admin key, which carries no
//! ML-DSA-65 key id, which keeps the key in effect and its id. From `V111` a turn carries its set's pair, which hands
//! over. Turns due together are each taken, or refused, in turn order.

use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::merkle::Relaid;
use crate::protocol::ProtocolVersion;
use crate::turns::{TurnAssignment, TurnReason, turn_end};
use crate::types::{AccountId, Millis};

impl Engine {
    /// Drops the refused turns before `turn`, which a turn in effect from it supersedes.
    pub(crate) fn drop_refused_before(&mut self, turn: u64) {
        self.record_refused_turns();
        self.daily_turns.refused.retain(|refused, _| *refused >= turn);
    }

    /// From `V108`, once the operator's ML-DSA-65 key id is recorded, takes each due turn up to `due`, the latest, in
    /// turn order, as each would have been taken at its own time: one naming the operator's address alone takes
    /// effect, the pair kept, one naming another address alone is refused (`refuse_due_turn`), each with its own
    /// event, and from `V111` one naming a pair takes effect with it. The assignments up to `due` are then dropped.
    pub(super) fn apply_due_turns_keeping_the_pair(&mut self, due: TurnAssignment, ts: Millis, events: &mut Events) {
        let assigned = self.daily_turns.assigned.range(..=due.turn).map(|(_, assigned)| *assigned);
        let due_turns: Vec<TurnAssignment> = assigned.filter(|assigned| assigned.applies_at <= ts).collect();
        for turn in due_turns {
            if self.refuses_handover_to(turn.admin_key, turn.admin_pq_key_id) {
                self.refuse_due_turn(turn, events);
                continue;
            }
            // `V8` on always records an operator, and `V51` is later.
            let operator = self.operator.as_mut().expect("V51 records an operator");
            if let Some(id) =
                turn.admin_pq_key_id.filter(|id| (turn.admin_key, Some(*id)) != (operator.address, operator.pq_key_id))
            {
                (operator.address, operator.pq_key_id) = (turn.admin_key, Some(id));
                self.operator_bounds.rotations += 1;
            }
            self.daily_turns.in_effect = Some(turn);
            // A turn in effect supersedes the refused ones before it.
            self.drop_refused_before(turn.turn);
        }
        self.drop_assignments_through(due.turn);
    }

    /// Refuses `due`, a turn whose time has come, as `TurnRefused`: the turn in effect stays, and from `V72` its set is
    /// kept for the turn's promotion, as at a mirror's refusal.
    fn refuse_due_turn(&mut self, due: TurnAssignment, events: &mut Events) {
        // The schedule can promote a turn no later turn in effect superseded, from the set that drew it.
        let promotable = self.daily_turns.in_effect.is_none_or(|in_effect| in_effect.turn <= due.turn);
        if self.protocol_version >= ProtocolVersion::V72 && promotable {
            self.daily_turns.refused.entry(due.turn).or_insert(due.set);
            self.record_relaid(Relaid::RefusedTurn(due.turn));
        }
        let reason = "it names an admin key with no ML-DSA-65 key id, and the operator's is recorded".to_owned();
        let TurnAssignment { turn, position, reason: cause, candidate, admin_key, .. } = due;
        events.push(Event::TurnRefused { turn, position, cause, candidate, admin_key, reason });
    }

    /// Why a credited assignment cannot apply its key at `applies_at`, if it cannot. From `V71` a
    /// promotion applies after its turn's end while no later turn is in effect: the schedule keeps the
    /// last drawn turn naming its member past its day, and finalises a promotion in it, or in the
    /// turn's last minutes, only then.
    pub(super) fn turn_refusal(
        &self,
        turn: u64,
        set: u32,
        reason: TurnReason,
        candidate: AccountId,
        admin_key: AccountId,
        applies_at: Millis,
    ) -> Option<String> {
        // A turn before the one in effect has ended too: the one in effect started at its end or later.
        let promoted = self.protocol_version >= ProtocolVersion::V71
            && reason == TurnReason::Promotion
            && self.daily_turns.in_effect.is_none_or(|in_effect| in_effect.turn <= turn);
        if turn_end(turn) <= self.now && !promoted {
            Some(format!("turn {turn} ended before its assignment was mirrored"))
        } else {
            self.daily_turns.set_refusal(set, candidate, admin_key, applies_at)
        }
    }
}
