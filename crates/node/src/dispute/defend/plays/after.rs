//! What a take-over of a reserved defence gave, learned from a read of the game after the take-over is sent. A take-over
//! that landed holds the defence whatever the read shows. The read can still trail the take-over's block, or fail, and
//! then the move computed before the take-over is dropped, and the play computes the move again.

use std::time::Duration;

use alloy::primitives::Address;
use tokio::time::sleep;
use tracing::debug;

use super::computed;
use super::game_at;
use crate::dispute::chain::{Due, Reads};
use crate::dispute::contract::GameState;
use crate::dispute::defend::stall::refusal_explained;
use crate::standby_key::chain::StandbyChain;

/// The most times the game is read after a landed take-over, one second apart. The reads go on while each read fails or
/// comes from a block before the take-over's. Thirty reads wait at most about thirty seconds. That is a small part of
/// the 15 minutes that a launch move of 30 minutes has left when a take-over can first be sent, at half its time.
pub(in crate::dispute::defend) const READS_AFTER_TAKE_OVER: u32 = 30;

/// A move of the game: its stage, the range of commands or steps it narrows, and its due (`stall::move_of`).
type Move = (u8, u64, u64, u64);

/// A read of the game after a take-over: the number and time of the block read, and the game's state there.
pub(in crate::dispute::defend) type Read = anyhow::Result<(u64, u64, GameState)>;

/// What a take-over gave.
#[derive(Debug)]
pub(in crate::dispute::defend) struct Outcome {
    /// The block from which the relayer holds the defence. It is none for a refusal that the game explains, and an
    /// error for any other refusal.
    pub opened: anyhow::Result<Option<u64>>,
    /// Whether the move computed before the take-over may be sent. It may only when a read after the take-over shows
    /// the relayer holding the defence in the move it was computed for, before that move's due.
    pub owed: bool,
}

/// Reads game `game` of the game contract `contract` at the latest block that `reader` agrees on, after a take-over
/// that the relayer `relayer` sent. Returns the block's number and time with the game's state.
///
/// When the take-over landed in block `landed`, the read is repeated while it fails, and while it comes from a block
/// before `landed` whose state does not show `relayer` holding the defence. The agreed block can trail the take-over's
/// receipt in this way. The game is read at most `READS_AFTER_TAKE_OVER` times, one second apart, and the last read is
/// returned. When the take-over did not land, the game is read once.
/// Error cases:
/// - the last read fails
pub(in crate::dispute::defend) async fn read_after<C: StandbyChain>(
    reader: &C,
    (contract, game): (Address, u64),
    (landed, relayer): (Option<u64>, Address),
) -> Read
where
    for<'a> C::Block<'a>: Send,
{
    let mut reads = 1;
    loop {
        let read = read_once(reader, contract, game).await;
        let again = match (&read, landed) {
            (_, None) => false,
            (Ok((number, _, state)), Some(landed)) => *number < landed && state.defender != relayer,
            (Err(e), Some(_)) => {
                debug!(game, "a read of the game after the take-over failed: {e:#}");
                true
            }
        };
        if !again || reads >= READS_AFTER_TAKE_OVER {
            return read;
        }
        reads += 1;
        sleep(Duration::from_secs(1)).await;
    }
}

/// Reads game `game` of the game contract `contract` once, at the latest block that `reader` agrees on. Returns the
/// block's number and time with the game's state.
/// Error cases:
/// - a read fails
async fn read_once<C: StandbyChain>(reader: &C, contract: Address, game: u64) -> Read
where
    for<'a> C::Block<'a>: Send,
{
    let block = reader.latest().await?;
    let (number, time) = (block.number(), block.time());
    let state = game_at(&block, contract, game).await?;
    Ok((number, time, state))
}

/// Returns what a take-over gave. The take-over took the move `stalled`, due by `due`, from the holder `from` to the
/// relayer `relayer`. `taken` is the take-over's own result, which is the block it landed in or the reason it was
/// refused. `after` is the read of the game after it, from `read_after`.
///
/// - A landed take-over holds the defence from the block it landed in, whatever the read shows.
/// - A refused take-over whose read shows the relayer holding the defence holds it from the read's block. Another
///   process that sends from the same relayer can take the defence over first.
/// - Any other refusal that the read explains opens nothing (`refusal_explained`). A refusal that the read does not
///   explain, or whose read failed, is an error.
pub(in crate::dispute::defend) fn outcome(
    taken: anyhow::Result<u64>,
    after: Read,
    (stalled, due, from): (Move, Due, Address),
    relayer: Address,
) -> Outcome {
    let owed = after.as_ref().is_ok_and(|(_, time, state)| computed::still_owed((stalled, due), state, relayer, *time));
    let opened = match (taken, after) {
        (Ok(landed), _) => Ok(Some(landed)),
        (Err(_), Ok((number, _, state))) if state.defender == relayer => Ok(Some(number)),
        (Err(e), Ok((_, _, state))) => {
            if refusal_explained(&state, from, due) {
                Ok(None)
            } else {
                Err(e)
            }
        }
        (Err(e), Err(read)) => Err(e.context(format!("the read of the game after the take-over failed: {read:#}"))),
    };
    Outcome { opened, owed }
}

#[cfg(test)]
mod tests {
    use alloy::primitives::Address;
    use anyhow::anyhow;

    use super::{Move, Read, outcome};
    use crate::dispute::contract::{GameHead, GameState, GameTail, stage};
    use crate::dispute::defend::stall::move_of;

    /// The relayer that sends the take-over.
    const RELAYER: Address = Address::repeat_byte(0xee);
    /// The holder whose move stalled.
    const HOLDER: Address = Address::repeat_byte(0x0c);
    /// The stalled move's due.
    const DUE: u64 = 2_000;

    /// The game in the stalled move, held by `defender`.
    fn game(defender: Address) -> GameState {
        let head = GameHead { defender, stage: stage::COMMANDS, lo: 3, hi: 9, due: DUE, ..Default::default() };
        GameState { head, tail: GameTail::default() }
    }

    /// The stalled move.
    fn stalled() -> Move {
        move_of(&game(HOLDER))
    }

    /// A read at block 7 and time 1,500 that finds `state`.
    fn read(state: GameState) -> Read {
        Ok((7, 1_500, state))
    }

    /// The outcome of a take-over whose own result is `taken` and whose read after it is `after`.
    fn of(taken: anyhow::Result<u64>, after: Read) -> (Option<Option<u64>>, bool) {
        let outcome = outcome(taken, after, (stalled(), DUE, HOLDER), RELAYER);
        (outcome.opened.ok(), outcome.owed)
    }

    #[test]
    fn a_landed_take_over_holds_and_sends_its_move_only_where_a_read_shows_that_move() {
        assert_eq!(of(Ok(8), read(game(RELAYER))), (Some(Some(8)), true), "the move it was computed for");
        let mut later = game(RELAYER);
        later.head.due = DUE + 900;
        assert_eq!(of(Ok(8), read(later)), (Some(Some(8)), false), "a later move");
        assert_eq!(of(Ok(8), read(game(HOLDER))), (Some(Some(8)), false), "a read that trails the take-over");
        assert_eq!(of(Ok(8), Err(anyhow!("no quorum"))), (Some(Some(8)), false), "a read that failed");
        assert_eq!(of(Ok(8), Ok((7, DUE, game(RELAYER)))), (Some(Some(8)), false), "a read at the move's due");
    }

    #[test]
    fn a_refused_take_over_that_finds_the_relayer_holding_checks_its_move() {
        let refused = || Err(anyhow!("the take-over's transaction reverted: NotStalled"));
        assert_eq!(of(refused(), read(game(RELAYER))), (Some(Some(7)), true), "held at the read's block");
        let mut later = game(RELAYER);
        later.head.due = DUE + 900;
        assert_eq!(of(refused(), read(later)), (Some(Some(7)), false), "another process played a move meanwhile");
    }

    #[test]
    fn a_refused_take_over_opens_nothing_or_fails_as_its_read_shows() {
        let refused = || Err(anyhow!("the take-over's transaction reverted: NotStalled"));
        let mut moved = game(HOLDER);
        moved.head.challengerToMove = true;
        assert_eq!(of(refused(), read(moved)), (Some(None), false), "the holder made its move");
        let unexplained = outcome(refused(), read(game(HOLDER)), (stalled(), DUE, HOLDER), RELAYER);
        assert!(unexplained.opened.is_err(), "the holder still owes the move");
        let failed = outcome(refused(), Err(anyhow!("no quorum")), (stalled(), DUE, HOLDER), RELAYER);
        let error = format!("{:#}", failed.opened.unwrap_err());
        assert!(error.contains("no quorum") && error.contains("NotStalled"), "both reasons in {error}");
    }
}
