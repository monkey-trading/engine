//! What an `engine.checkpoint.v3` signs beyond v2's fields, so a posted checkpoint names the log behind it: the
//! cumulative command prefix after its seq, the stamp of the command at its seq, the digest of the input counters
//! its state consumed (zero until the counters exist), the vault signer epoch and the turn assignment it was signed
//! under, the command seal chain's link at its seq, and the root over the prefix points through its interval
//! (`log::points`). The vault stores each field and holds the stamp to block time.

use engine_core::Engine;
use engine_core::eip712::B256;
use serde::{Deserialize, Serialize};

/// The turn assignment a checkpoint was signed under: the taken turn, while it is the turn in effect, with the
/// release and generation the enclave's keys are sealed in, as an `engine.log-head.v2` head binds them; while no turn
/// runs, turn and position zero beside that release and generation, so every checkpoint names the release it was
/// made under, whose replay dispute guest the game selects (`ReleasePrograms`), or all zero with no sealed keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assignment {
    pub turn: u64,
    pub position: u16,
    pub release: B256,
    pub generation: u64,
}

/// A v3 checkpoint's fields beyond v2's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckpointV3 {
    /// The cumulative command prefix after the checkpoint's seq (`extend_command_prefix`).
    pub prefix: B256,
    /// The stamp of the command at the checkpoint's seq, in milliseconds.
    pub stamp: u64,
    /// The digest of the input counters the checkpoint's state consumed; zero until they are counted.
    pub inputs: B256,
    /// The vault signer epoch it was signed under, zero with no vault.
    pub epoch: u64,
    pub assignment: Assignment,
    /// The command seal chain's link at the checkpoint's seq: the link its command's seal signs.
    pub seal_link: B256,
    /// The root over the prefix points through the interval from its parent (`log::points`).
    pub points: B256,
}

impl Assignment {
    /// The assignment `engine`'s state names: the taken turn, when it is the turn in effect, under `keys`, the
    /// release and generation the enclave's keys are sealed in for its turns, with none `sealed`, as on a node whose
    /// rotation switch is off, and with neither the release that took the turn at generation zero. Otherwise no turn, as before a turn runs, between a boundary and its member's
    /// `TurnTaken`, and once an installation ends the turns, beside `sealed`, the release and generation the keys are
    /// sealed in, or none. A release a member moves to within its turn takes the keys in a later generation and logs
    /// no second `TurnTaken`, so the keys, not the log, name both.
    pub(crate) fn of(engine: &Engine, keys: Option<(B256, u64)>, sealed: Option<(B256, u64)>) -> Self {
        let turns = engine.daily_turns();
        match (turns.taken, turns.in_effect) {
            (Some(taken), Some(effect)) if (taken.turn, taken.position) == (effect.turn, effect.position) => {
                let (release, generation) = keys.or(sealed).unwrap_or((taken.release, 0));
                Self { turn: taken.turn, position: taken.position, release, generation }
            }
            _ => sealed.map_or_else(Self::default, |(release, generation)| Self {
                release,
                generation,
                ..Self::default()
            }),
        }
    }

    /// Whether `engine`'s state names this assignment (`of`) under the release and generation it signs, which the
    /// log does not hold: a replay checks the turn and position; the vault keeps the release and generation as
    /// signed, for the schedule's revisions to hold them to while a turn runs and the dispute game to select the
    /// release's guest by.
    pub(crate) fn named_by(&self, engine: &Engine) -> bool {
        let signed = Some((self.release, self.generation));
        Self::of(engine, signed, signed) == *self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_turn_names_no_turn_beside_the_sealed_release() {
        let engine = Engine::default();
        let (release, generation) = (B256::from([1; 32]), 7);
        assert_eq!(Assignment::of(&engine, Some((release, generation)), None), Assignment::default());
        let sealed = Assignment::of(&engine, None, Some((release, generation)));
        assert_eq!(sealed, Assignment { release, generation, ..Assignment::default() });
        assert!(Assignment::default().named_by(&engine), "a checkpoint from before releases were bound");
        assert!(sealed.named_by(&engine), "a release with no turn");
        let some = Assignment { turn: 3, position: 1, release: B256::from([1; 32]), generation: 2 };
        assert!(!some.named_by(&engine), "an assignment the state does not name");
        let position_alone = Assignment { position: 2, ..sealed };
        assert!(!position_alone.named_by(&engine), "a position with no turn");
    }

    #[test]
    fn the_fields_serialize_by_name() {
        let v3 = CheckpointV3 {
            prefix: B256::from([1; 32]),
            stamp: 1_800_000_000_000,
            inputs: B256::ZERO,
            epoch: 2,
            assignment: Assignment { turn: 9, position: 1, release: B256::from([3; 32]), generation: 4 },
            seal_link: B256::from([5; 32]),
            points: B256::from([6; 32]),
        };
        let json = serde_json::to_value(v3).unwrap();
        for field in ["prefix", "stamp", "inputs", "epoch", "assignment", "seal_link", "points"] {
            assert!(json.get(field).is_some(), "{field}");
        }
        assert_eq!(serde_json::from_value::<CheckpointV3>(json).unwrap(), v3);
    }
}
