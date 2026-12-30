//! Proving a replay dispute's last micro-step. A side computes what the proof makes public from the lists both sides
//! posted (`play::Side::statement`), opens a verification session of it with `ReplayProofs`, has the session's verifier
//! verify it, and decides the game by it within the session's time.
//!
//! Until the release's zkVM guest and its on-chain verifier are deployed, the prover is a stand-in for development:
//! the stand-in verifier (`contracts/test/mocks/StepVerifierStandIn.sol`) takes a published development key's
//! signature over a session's program and statement in place of a proof. A `production` build refuses it.

use alloy::primitives::{Address, B256, U256, keccak256};
use alloy::sol_types::SolCall;
use anyhow::Context;
use k256::ecdsa::SigningKey;
use tracing::info;

use crate::dispute::chain::{Due, Reads, Sends, refused};
use crate::dispute::contract::{
    ChallengeState, GameState, decideCall, openSessionCall, proofDigestCall, sessionAtCall, sessionCountOfCall,
    sessionOfCall, stage, stepCall, verifiedCall,
};
use crate::dispute::play::{Played, Side};

/// A stand-in prover: the development key whose signature the stand-in verifier takes for a proof, and the statement of
/// each game it proves, kept with the hash of what it binds (`binding`) so a poll replays nothing while that stands.
pub(crate) struct Prover {
    key: SigningKey,
    statements: std::sync::Mutex<std::collections::BTreeMap<u64, (B256, Vec<u8>)>>,
}

impl std::fmt::Debug for Prover {
    /// The key's address alone.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Prover").field("address", &self.address()).finish()
    }
}

impl Prover {
    /// The stand-in prover signing with `key`.
    pub(crate) fn stand_in(key: SigningKey) -> Self {
        Self { key, statements: Default::default() }
    }

    /// The address of the key the stand-in verifier names.
    pub(crate) fn address(&self) -> Address {
        Address::from(engine_core::eip712::address(self.key.verifying_key()).0)
    }

    /// Advances the proof of `game`'s last step by one transaction: opens a session of its statement while `opens`, the
    /// proof window, has the stand-in verifier verify it, or decides the game by it.
    /// Error cases:
    /// - a read fails, the statement cannot be computed, or a transaction is refused for any reason but that another
    ///   made the same move
    pub(crate) async fn prove(
        &self,
        side: &Side<'_>,
        (reads, sends): (&impl Reads, &impl Sends),
        game: u64,
        (state, challenge): (&GameState, &ChallengeState),
        opens: bool,
    ) -> anyhow::Result<Played> {
        let bound = binding(state, challenge);
        let statement = self.kept(game, bound, side.statement(reads, sends, game, state, challenge)).await?;
        let proofs = side.deployment.proofs;
        let sessions = (proofs, side.deployment.session_time);
        // A session opens by the proof window's end, and each is verified and decided by the end of its own time.
        let proving_from = if state.stage == stage::LISTS { state.due } else { state.provingFrom };
        let opens_by = proving_from.saturating_add(side.deployment.proof_window);
        let (next, verified_by) = next(reads, sessions, (game, keccak256(&statement)), opens).await?;
        match next {
            Next::Wait => Ok(Played::Waiting),
            Next::Open => {
                info!(game, step = state.lo, "opening a verification session of the last step");
                let call = openSessionCall { game: U256::from(game), statement: statement.into() };
                send((sends, opens_by), proofs, "open session", call).await
            }
            Next::Verify { verifier, session } => {
                let digest = reads.view(verifier, proofDigestCall { session }).await?;
                let signature = self.sign(digest)?;
                send((sends, verified_by), verifier, "verify", stepCall { session, signature }).await
            }
            Next::Decide(session) => {
                info!(game, session = %session, "deciding the game by its verified proof");
                let call = decideCall { session, statement: statement.into() };
                send((sends, verified_by), proofs, "decide", call).await
            }
        }
    }

    /// The statement of `game` kept for `bound`, what it binds, or else `compute`'s, kept in its place. A statement is
    /// computed again whenever what it binds changes.
    /// Error cases:
    /// - `compute` fails
    async fn kept(
        &self,
        game: u64,
        bound: B256,
        compute: impl Future<Output = anyhow::Result<Vec<u8>>>,
    ) -> anyhow::Result<Vec<u8>> {
        let kept = self.statements.lock().expect("the statements' lock").get(&game).cloned();
        if let Some((from, statement)) = kept
            && from == bound
        {
            return Ok(statement);
        }
        let statement = compute.await?;
        self.statements.lock().expect("the statements' lock").insert(game, (bound, statement.clone()));
        Ok(statement)
    }

    /// The stand-in's signature over `digest`: r, s and v of 27 or 28.
    /// Error cases:
    /// - the key cannot sign
    fn sign(&self, digest: B256) -> anyhow::Result<alloy::primitives::Bytes> {
        let (signature, recovery) = self.key.sign_prehash_recoverable(digest.as_slice());
        let mut bytes = signature.to_bytes().to_vec();
        bytes.push(27 + recovery.to_byte());
        Ok(bytes.into())
    }
}

/// The hash of what a statement of `state`'s last step binds of the game: the step, the command and its stamp, I, the
/// claim agreed before the step, the challenge's release and both sides' lists. A statement is computed again whenever
/// any of them changes, as a reorganisation can change one and leave the lists alone.
pub(crate) fn binding(state: &GameState, challenge: &ChallengeState) -> B256 {
    let tail = &state.tail;
    let step = (state.lo, state.commandSeq, state.stamp, tail.agreed.clone(), challenge.release);
    let input = (tail.inputRoot, state.inputLength, tail.inputSeal);
    let lists = (state.defenderListed, state.challengerListed, tail.defenderList, tail.challengerList);
    keccak256(alloy::sol_types::SolValue::abi_encode(&(step, input, lists)))
}

/// The proof's next move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Next {
    /// Open a session of the statement.
    Open,
    /// Have `verifier` verify its session `session`.
    Verify { verifier: Address, session: U256 },
    /// Decide the game by the proofs contract's session.
    Decide(U256),
    /// Nothing: no session to prove in, and none may open.
    Wait,
}

/// The proof's next move in `game`, of the statement hashing to `hash`, among the sessions of that statement the proofs
/// contract at `proofs` lists for the game, still inside their `session_time`: the oldest of them, which it decides by
/// once verified and has its verifier verify until then, so no session anyone opens later draws the proof away from it,
/// else a new one while `opens`. Sessions of other statements are listed apart and never read. The list runs in the
/// order the sessions opened, so those past their time come first and the oldest live one is found by halving the
/// list: a number of reads that grows with the logarithm of the sessions anyone opened, however many. With the move
/// comes the time the chosen session ends, by which a verification or decision in it must land; zero with none.
/// Error cases:
/// - a read fails
async fn next(
    reads: &impl Reads,
    (proofs, session_time): (Address, u64),
    (game, hash): (u64, B256),
    opens: bool,
) -> anyhow::Result<(Next, Due)> {
    let game_id = U256::from(game);
    let count: U256 = reads.view(proofs, sessionCountOfCall { game: game_id, statement: hash }).await?;
    let count = u64::try_from(count).context("a session count past u64")?;
    let (mut lo, mut hi, mut oldest_live) = (0, count, None);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let call = sessionAtCall { game: game_id, statement: hash, index: U256::from(mid) };
        let id = reads.view(proofs, call).await?;
        let session = reads.view(proofs, sessionOfCall { session: id }).await?;
        if reads.time() < session.openedAt.saturating_add(session_time) {
            (hi, oldest_live) = (mid, Some((id, session)));
        } else {
            lo = mid + 1;
        }
    }
    let Some((id, session)) = oldest_live else { return Ok((if opens { Next::Open } else { Next::Wait }, 0)) };
    let ends = session.openedAt.saturating_add(session_time);
    if reads.view(session.verifier, verifiedCall { session: session.verifierSession }).await? {
        return Ok((Next::Decide(id), ends));
    }
    Ok((Next::Verify { verifier: session.verifier, session: session.verifierSession }, ends))
}

/// Sends `call` to `to` by `due`, reading a refusal as the move already made.
async fn send<C: SolCall + Send>(
    (sends, due): (&impl Sends, Due),
    to: Address,
    what: &'static str,
    call: C,
) -> anyhow::Result<Played> {
    match sends.send(to, call.abi_encode(), due).await {
        Ok(block) => Ok(Played::Moved(what, block)),
        Err(e) if refused(&e) => Ok(Played::Waiting),
        Err(e) => Err(e.context(format!("sending {what}"))),
    }
}

#[cfg(test)]
mod tests;
