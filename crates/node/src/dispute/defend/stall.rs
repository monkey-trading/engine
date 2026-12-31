//! Decides when the node may take over a reserved defence that another account holds. The rule is the one the game's
//! `takeOver` applies, so a take-over the node sends lands.

use alloy::primitives::U256;

use alloy::primitives::Address;

use crate::dispute::chain::Reads;
use crate::dispute::contract::{GameHead, outcome, stage, takenOverAtCall};
use crate::dispute::play::Deployment;

/// Returns whether the defender of `game` has left a move it owes unmade for half the move's time at `now`. It owes a
/// round's claims, the opening or its list. The move must still be due, and no publication may hold the game. A
/// defender whose process has stopped stalls this way. So does a defender that cannot compute the move.
pub(super) fn stalled(game: &GameHead, now: u64, move_time: u64) -> bool {
    let owes = owes(game);
    owes && !game.suspended && now < game.due && now.saturating_add(move_time / 2) >= game.due
}

/// Returns whether the defender of `game` owes the next move.
pub(super) fn owes(game: &GameHead) -> bool {
    match game.stage {
        stage::COMMANDS | stage::OPENING | stage::STEPS => !game.challengerToMove,
        stage::LISTS => !game.defenderListed,
        _ => false,
    }
}

/// The move a game's defender is on: its stage, its range and its due.
pub(super) fn move_of(game: &GameHead) -> (u8, u64, u64, u64) {
    (game.stage, game.lo, game.hi, game.due)
}

/// Returns whether `game`, read after a take-over from `from` of the move due by `due` was refused, shows why with no
/// harm to the defence. The holder made the move, another account took the defence, a publication paused the game, or
/// the game ended without the defence losing. A game the defence lost, or one where `from` still owes that move, shows
/// no such reason.
pub(super) fn refusal_explained(game: &GameHead, from: Address, due: u64) -> bool {
    if game.stage == stage::OVER {
        return !matches!(game.outcome, outcome::CHALLENGER_WON | outcome::BOTH_LOST);
    }
    game.defender != from || !owes(game) || game.due != due || game.suspended
}

/// Returns whether `game` ended with its defence lost.
pub(super) fn lost(game: &GameHead) -> bool {
    game.stage == stage::OVER && matches!(game.outcome, outcome::CHALLENGER_WON | outcome::BOTH_LOST)
}

/// Returns whether the game at `block` takes a take-over of the reserved defence `reserved`, whose state is `game`. Its
/// defender must have stalled. The move must not have changed hands already, which the game allows once a move.
/// Error cases:
/// - the read of the game's last hand-over fails
pub(super) async fn takes_over(
    block: &impl Reads,
    deployment: &Deployment,
    (reserved, game): (u64, &GameHead),
) -> anyhow::Result<bool> {
    if !stalled(game, block.time(), deployment.move_time) {
        return Ok(false);
    }
    let taken = block.view(deployment.game, takenOverAtCall { game: U256::from(reserved) }).await?;
    Ok(taken != game.due)
}
