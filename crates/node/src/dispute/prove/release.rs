//! A side's proof of a game's last step with the release's guest. The side waits for its backend's proof, then opens a
//! verification session, feeds the proof's parts to the session's verifier, and decides the game by the session.
//!
//! A session opens only once the proof is made, so a slow proof uses none of a session's time. The side starts feeding
//! a session only while more than a quarter of a session's time is left, enough for a whole feed. With no such
//! session, the side opens its own while the proof window is open. Anyone may open sessions, so a session that someone
//! else opened never draws the feed once it is about to expire. Once the side has started feeding a session, it keeps
//! feeding that session while the session is live, so a feed that runs slow is not started again in a new session. The
//! queue holds that session in memory, and after a restart the side chooses again.
//!
//! The side reports `Played::Unproved`, which pages Critical, when its proof cannot finish within the game's proof
//! window and session time. That happens in three cases:
//!
//! - the guest program that the challenge's release records is none of the backend's guests, so no proof the backend
//!   makes can verify;
//! - the proof still waits for the backend, and less than a quarter of the proof window is left;
//! - the proof window has closed with no session of the proof live, as when the last session's time ran out before its
//!   proof was fed.
//!
//! A proof that is being made pages only through the third case, since a proof within the guest's budget can take most
//! of the window. A failed proof, and a transaction that the verifier rejects, are errors, which page once they have
//! lasted for a quarter of a move's time (`crate::dispute::alerts`). The alert's episode ends with the side's next
//! move.

use alloy::primitives::{B256, U256, keccak256};
use anyhow::anyhow;
use tracing::info;

use crate::dispute::chain::{Reads, Sends};
use crate::dispute::contract::{decideCall, openSessionCall, programOfCall, programsCall};
use crate::dispute::play::{Deployment, Played, Window};
use crate::dispute::prove::queue::{Ask, Queue, Status};
use crate::dispute::prove::{Next, Step, Verified, next, send};

/// The share of the proof window below which a proof that still waits for the backend is reported. A quarter leaves an
/// operator time to act.
const LATE_SHARE: u64 = 4;
/// The share of a session's time that a session must have left for the side to start feeding it. A feed sends about
/// 70 transactions, one at each poll, which takes minutes. A quarter of the launch's one-hour session time is 15
/// minutes.
const FEED_SHARE: u64 = 4;

/// One game's proof with the release's guest.
pub(super) struct Proving<'a> {
    pub queue: &'a std::sync::Arc<Queue>,
    pub deployment: Deployment,
    pub game: u64,
    pub step: &'a std::sync::Arc<Step>,
}

impl Proving<'_> {
    /// Makes the side's next move in the proof of its game's last step, for the challenge's `release`, while `window`
    /// is the game's proof window.
    /// Error cases:
    /// - a read fails, or the backend failed to prove the step or to give its programs
    /// - the verifier rejects the proof's parts
    /// - a session or a decision is rejected for any reason but that another transaction made the same move
    pub(super) async fn next_move(
        &self,
        (reads, sends): (&impl Reads, &impl Sends),
        release: B256,
        window: Window,
    ) -> anyhow::Result<Played> {
        let proofs = self.deployment.proofs;
        let hash = keccak256(&self.step.statement);
        let sessions = (proofs, self.deployment.session_time);
        let min_left = self.deployment.session_time / FEED_SHARE;
        let feeding = self.queue.feeding(self.game, hash);
        let (next, verified_by) =
            next(reads, sessions, (self.game, hash), (window.opens, min_left, feeding), Verified::Record).await?;
        let (verifier, session, id) = match next {
            Next::Decide(session) => {
                info!(game = self.game, session = %session, "deciding the game by its verified proof");
                let call = decideCall { session, statement: self.step.statement.clone().into() };
                return send((sends, verified_by), proofs, "decide", call).await;
            }
            Next::Wait => {
                let closed = window.closes_at;
                return Ok(Played::Unproved(format!(
                    "the proof window closed at {closed} with no session of proof {hash} live"
                )));
            }
            Next::Verify { verifier, session, id } => (Some(verifier), session, id),
            Next::Open => (None, U256::ZERO, U256::ZERO),
        };
        // A session needs the proof, which only a guest of the program that the challenge's release records can make.
        let program = reads.view(reads.view(proofs, programsCall {}).await?, programOfCall { release }).await?;
        let held = self.queue.programs().await?;
        if !held.contains(&program) {
            return Ok(Played::Unproved(format!(
                "release {release} records the guest program {program}, and this side's prover holds guests of {held:?}"
            )));
        }
        let keep_until = window.closes_at.saturating_add(self.deployment.session_time);
        let ask = Ask { hash, step: self.step, program, deadline: window.closes_at, keep_until };
        let proof = match self.queue.proof(ask, reads.time()) {
            Status::Ready(proof) => proof,
            status => return self.waiting((status, hash), window, reads.time()),
        };
        let Some(verifier) = verifier else {
            info!(game = self.game, proof = %hash, "opening a verification session of the last step");
            let call = openSessionCall { game: U256::from(self.game), statement: self.step.statement.clone().into() };
            return send((sends, window.closes_at), proofs, "open session", call).await;
        };
        let run = self.queue.run(hash, verifier, program, &proof, reads).await?;
        self.queue.feed(self.game, hash, id);
        run.feed((reads, sends), (verifier, session, verified_by), &proof).await
    }

    /// Returns what a poll does while its proof, the statement hashing to `hash`, is not made, by the queue's `status`.
    /// A proof that waits for the backend with less than a quarter of the proof window left is reported. A proof being
    /// made, or one waiting with more time left, waits.
    /// Error cases:
    /// - the backend failed to prove the step, and no attempt has succeeded since; the queue makes the proof again
    fn waiting(&self, (status, hash): (Status, B256), window: Window, now: u64) -> anyhow::Result<Played> {
        let left = window.closes_at.saturating_sub(now);
        match status {
            Status::Failed(error) => {
                Err(anyhow!("the proof {hash} of the last step failed, and is made again: {error}"))
            }
            Status::Waiting if left < self.deployment.proof_window / LATE_SHARE => Ok(Played::Unproved(format!(
                "proof {hash} still waits for the prover, and its window closes in {left} s"
            ))),
            _ => Ok(Played::Waiting),
        }
    }
}

#[cfg(test)]
mod tests;
