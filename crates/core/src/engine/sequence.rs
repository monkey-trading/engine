//! Why a command is refused before it applies: it is out of sequence, or its stamp is out of range.

use crate::types::Millis;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum SequenceError {
    #[error("expected seq {expected}, got {got}")]
    Gap { expected: u64, got: u64 },
    #[error("time went backwards: {last} -> {got}")]
    TimeReversed { last: Millis, got: Millis },
    #[error("stamp {got} at seq {seq} is past the end of 9999, the latest the engine accepts")]
    StampOutOfRange { seq: u64, got: Millis },
}
