//! How a side sends a move to the game. A move anyone may make is refused once another transaction made it. A move only
//! this side may make is refused for a reason of its own.

use alloy::primitives::U256;
use alloy::sol_types::SolCall;
use tracing::debug;

use crate::dispute::chain::{Due, Reads, Sends, bond_of, refused};
use crate::dispute::contract::{GameState, kind, requestCall};
use crate::dispute::play::{Played, Side};

impl Side<'_> {
    /// Sends `call`, a move anyone may make, by `due`. A refusal means another transaction already made the move.
    pub(super) async fn attempt<C: SolCall + Send>(
        &self,
        (sends, due): (&impl Sends, Due),
        what: &'static str,
        call: C,
    ) -> anyhow::Result<Played> {
        match sends.send(self.deployment.game, call.abi_encode(), due).await {
            Ok(block) => Ok(Played::Moved(what, block)),
            Err(e) if refused(&e) => {
                debug!(what, "the move was refused: {e:#}");
                Ok(Played::Waiting)
            }
            Err(e) => Err(e.context(format!("sending {what}"))),
        }
    }

    /// Sends `call`, a move only this side may make, by the deadline `state` gives for it. The deadline is the game's
    /// own, so no caller can name another. No other transaction makes the move. The side also reads the game only at or
    /// past the block of its last move (`play_after`). A refusal is therefore the move's own, which is reported and
    /// never read as made.
    pub(super) async fn own<C: SolCall + Send>(
        &self,
        sends: &impl Sends,
        state: &GameState,
        what: &'static str,
        call: C,
    ) -> anyhow::Result<Played> {
        match sends.send(self.deployment.game, call.abi_encode(), state.due).await {
            Ok(block) => Ok(Played::Moved(what, block)),
            Err(e) if refused(&e) => Ok(Played::Refused(what, format!("{e:#}"))),
            Err(e) => Err(e.context(format!("sending {what}"))),
        }
    }

    /// Asks the game for the publication of `game`'s disputed command, by `due`, a move only this side may make. The
    /// request's `maxDeposit` is the availability bond read through `reads`. The game therefore rejects the request
    /// when the bond rises before the request lands.
    /// Error cases:
    /// - a read fails, or the send fails for a reason other than a refusal
    pub(super) async fn request(
        &self,
        reads: &impl Reads,
        sends: &impl Sends,
        game: u64,
        state: &GameState,
    ) -> anyhow::Result<Played> {
        let deposit = bond_of(reads, self.deployment.game, kind::AVAILABILITY).await?;
        let call = requestCall { game: U256::from(game), maxDeposit: deposit };
        self.own(sends, state, "request", call).await
    }
}
