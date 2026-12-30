//! The rules a side's play reads: which claims the challenger answers with, how a posted list reads, what may be done
//! while proving, the first round's points inside a command, and the checks a copy's standing meets.

use alloy::primitives::B256;
use anyhow::ensure;
use engine_core::machine::InputCommitment;
use engine_core::witness::Listed;

use super::Deployment;
use crate::dispute::contract::{GameClaim, GameState, stage};

/// The challenger's claims between commands at a round's points, from its log's `log`, with the prefix over the events
/// its copy's entries carry at each point (`logged`), and the defender's `theirs`: its log's claim at each point, but the
/// defender's own claim wherever that names a prefix neither of its log's prefixes is. A defender that forks the command
/// prefix at a point, onto a command it can publish, is so never disputed at the fork: the game keeps a range from a
/// forked claim, and no command's identity extends a forked prefix to one of the log's, which every range ends at, so
/// the defender cannot open the command it narrows to. A defender whose prefix is the entries' own, over events no
/// replay computes, is disputed at the first such entry, whose HALT digest the proof decides against it.
pub(crate) fn answer_claims((log, logged): (Vec<GameClaim>, &[B256]), theirs: &[GameClaim]) -> Vec<GameClaim> {
    log.into_iter()
        .zip(logged)
        .zip(theirs)
        .map(|((own, logged), theirs)| match theirs.second == own.second || theirs.second == *logged {
            true => own,
            false => theirs.clone(),
        })
        .collect()
}

/// A side's posted list as the guest reads it (`engine_core::guest::posted_list`): only the entries a witness can give,
/// so an opponent's list that names a key no witness gives leaves the statement the proof makes computable.
pub(crate) fn read_list(posted: &[u8]) -> Vec<Listed> {
    engine_core::guest::posted_list(posted)
}

/// What a side may do at `now` in a game of `deployment` whose proving opened at `proving_from`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Proving {
    /// Prove within the game's proof window.
    Prove(Window),
    /// End the game: the window and every session's time have passed with no decision.
    Timeout,
}

/// A game's proof window, as a side reads it at one block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Window {
    /// Whether a session may open, which it may only inside the window. Past the window, a session opened inside it
    /// still decides within its own time.
    pub opens: bool,
    /// When the window closes, in Unix seconds.
    pub closes_at: u64,
}

/// Returns when the game's proof window ends. A game past its lists opened proving at `provingFrom`. One still at its
/// lists opens it at the lists' deadline.
pub(crate) fn proof_window(deployment: &Deployment, state: &GameState) -> u64 {
    let proving_from = if state.stage == stage::LISTS { state.due } else { state.provingFrom };
    proving_from.saturating_add(deployment.proof_window)
}

/// What a side may do at `now` in a game of `deployment` whose proof window ends at `window_end`.
pub(crate) fn proving(deployment: &Deployment, window_end: u64, now: u64) -> Proving {
    if now >= window_end.saturating_add(deployment.session_time) {
        return Proving::Timeout;
    }
    Proving::Prove(Window { opens: now < window_end, closes_at: window_end })
}

/// The interior points of the first round inside a command of `horizon` steps.
pub(crate) fn top_points(horizon: u64) -> Vec<u64> {
    (1..16).map(|i| u64::try_from(u128::from(horizon) * i / 16).expect("below the horizon")).collect()
}

/// Whether the game's I is `own`, the input of the command the side's log holds: its encoding's root, its length and
/// its seal, all a publication can show. The stamp the defender opened with is no part of it.
pub(crate) fn names_input(own: InputCommitment, state: &GameState) -> bool {
    let InputCommitment { root, len, seal } = own;
    (root, len, seal.unwrap_or_default()) == (state.tail.inputRoot, state.inputLength, state.tail.inputSeal)
}

/// Requires a copy standing before the command at `seq` at state root `root` and prefix `prefix` to stand at `agreed`,
/// the claim the game agrees there.
pub(super) fn stands_at(root: &[u8; 32], prefix: B256, agreed: &GameClaim, seq: u64) -> anyhow::Result<()> {
    let at = GameClaim { root: B256::from(*root), second: prefix };
    ensure!(at == *agreed, "this side's copy does not stand at the claim agreed before seq {seq}");
    Ok(())
}
