//! Computes a stalled holder's move before the take-over is sent. A holder that is only slow can still make its move
//! while the move is computed, and then keeps its defence. Once the take-over lands, the relayer sends the move at once.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use alloy::primitives::Address;
use alloy::rpc::types::{Filter, Log};
use anyhow::Context;
use tracing::debug;

use crate::dispute::chain::{Due, Reads, Sends, Submits};
use crate::dispute::contract::GameHead;
use crate::dispute::defend::DeadlineSends;
use crate::dispute::defend::stall::move_of;
use crate::dispute::play::{Played, Side};

/// A move a play computed for another account, and the calls it would send, each to its contract by its due.
pub(in crate::dispute::defend) struct Computed {
    what: &'static str,
    calls: Vec<(Address, Vec<u8>, Due)>,
}

impl Computed {
    /// A move named `what` that sends `calls`, for a test.
    #[cfg(test)]
    pub(in crate::dispute::defend) fn new(what: &'static str, calls: Vec<(Address, Vec<u8>, Due)>) -> Self {
        Self { what, calls }
    }
}

/// Returns whether `game`, read at `now`, still owes the move that was computed at the stalled move `stalled`, due by
/// `due`. The game's defender must be `defender`. Its stage, range and due must be the stalled move's, and the due must
/// still be ahead. A take-over that lands in a later move would otherwise post the earlier move's claims as the later
/// one's.
pub(in crate::dispute::defend) fn still_owed(
    (stalled, due): ((u8, u64, u64, u64), Due),
    game: &GameHead,
    defender: Address,
    now: u64,
) -> bool {
    game.defender == defender && move_of(game) == stalled && now < due
}

/// The sends of a play that stands in for `holder`. It keeps each call the play would send, and sends none.
struct Kept<'a, S> {
    holder: Address,
    sends: &'a DeadlineSends<S>,
    calls: Mutex<Vec<(Address, Vec<u8>, Due)>>,
}

impl<S: Submits> Sends for Kept<'_, S> {
    fn sender(&self) -> Address {
        self.holder
    }

    async fn send(&self, to: Address, data: Vec<u8>, due: Due) -> anyhow::Result<u64> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner).push((to, data, due));
        Ok(0)
    }

    async fn logs(&self, filter: Filter) -> anyhow::Result<Vec<Log>> {
        self.sends.logs(filter).await
    }
}

/// Returns the move `holder` owes in `game` at `block`. A play of `side` computes the move, and the move holds the calls
/// that play would send. Each call is due by `due`. Returns nothing when the play makes no move by `due`. Also returns
/// nothing when the play cannot compute the move yet. The play after the take-over then computes the move again.
pub(super) async fn holders_move<S: Submits>(
    side: &Side<'_>,
    (block, sends): (&impl Reads, &DeadlineSends<S>),
    (game, holder, due): (u64, Address, Due),
) -> Option<Computed> {
    let kept = Kept { holder, sends, calls: Mutex::default() };
    match side.play(block, &kept, game).await {
        Ok(Played::Moved(what, _)) => {
            let calls = kept.calls.into_inner().unwrap_or_else(PoisonError::into_inner);
            // A move of another round than the stalled one, as when the holder moved meanwhile, is left to the play.
            calls.iter().all(|(_, _, at)| *at == due).then_some(Computed { what, calls })
        }
        Ok(_) => None,
        Err(e) => {
            debug!(game, "the stalled holder's move could not be computed before the take-over: {e:#}");
            None
        }
    }
}

/// Sends `computed` from the relayer, the move of `game` the take-over now lets it make, and records in `landed` the
/// block it landed in.
/// Error cases:
/// - a call is refused, or does not land by its due
pub(in crate::dispute::defend) async fn send<S: Submits>(
    sends: &DeadlineSends<S>,
    Computed { what, calls }: Computed,
    (game, landed): (u64, &mut BTreeMap<u64, u64>),
) -> anyhow::Result<Played> {
    let mut block = 0;
    for (to, data, due) in calls {
        block = sends.send(to, data, due).await.with_context(|| format!("sending {what} after the take-over"))?;
    }
    landed.insert(game, block);
    Ok(Played::Moved(what, block))
}
