//! The commands applied alone: nothing else runs in their command, no market, rollover or corporate catch-up, so
//! the next command catches up. From `V51` a turn taken, which a benchmark hold can then admit ahead of the
//! snapshot, and from `V112` a resumption after a rollback, whose markets are in their pre-open windows before
//! any of them is processed (`pre_open`).

use crate::command::Command;
use crate::engine::Engine;
use crate::event::Event;
use crate::protocol::ProtocolVersion;

impl Engine {
    /// Applies `cmd` if it is applied alone, returning whether it was.
    pub(super) fn apply_alone(&mut self, cmd: &Command, events: &mut Vec<Event>) -> bool {
        match cmd {
            Command::TurnTaken { turn, release } if self.protocol_version >= ProtocolVersion::V51 => {
                self.take_turn(*turn, *release, events)
            }
            Command::ResumeAfterRollback(rollback) => self.resume_after_rollback(rollback, events),
            _ => return false,
        }
        true
    }
}
