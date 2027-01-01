//! This module proves a replay dispute's last micro-step. A side computes the guest's input for the step, and the
//! statement that a proof of it makes public, from the lists both sides posted (`play::Side::step`). The side opens a
//! verification session of the statement with `ReplayProofs`, has the session's verifier verify a proof of it, and
//! decides the game by the session within the session's time.
//!
//! A side proves in one of two ways:
//!
//! - With the release's prover, the guest program that the challenge's release records proves the step through SP1
//!   (`release`). A backend makes the proof (`queue::Backend`). Proofs that several games need at once wait in a queue
//!   (`queue`). The local backend runs `engine-guest` on the side's own machine (`local`). Once the proof is made, the
//!   side opens a session and feeds the proof's parts to `Sp1StepVerifier`, one transaction a poll (`session`).
//! - With the stand-in prover, for development, the stand-in verifier (`contracts/test/mocks/StepVerifierStandIn.sol`)
//!   accepts a published development key's signature over a session's program and statement in place of a proof. A
//!   `production` build rejects the stand-in.
//!
//! A side whose proof cannot finish within the game's proof window and session time reports it as
//! `Played::Unproved`, which pages Critical (`crate::dispute::alerts`).

pub(crate) mod cloud;
pub(crate) mod local;
pub(crate) mod parts;
pub(crate) mod queue;
mod release;
pub(crate) mod session;

use std::sync::Arc;

use alloy::primitives::{Address, B256, U256, keccak256};
use alloy::sol_types::SolCall;
use anyhow::Context;
use k256::ecdsa::SigningKey;
use prometheus_client::metrics::gauge::Gauge;
use tracing::info;

use crate::config::{ProverSection, Values};
use crate::dispute::chain::{Due, Reads, Sends, refused};
use crate::dispute::contract::{
    ChallengeState, GameState, ProofSession, decideCall, openSessionCall, proofDigestCall, sessionAtCall,
    sessionCountOfCall, sessionOfCall, stepCall, verifiedCall,
};
use crate::dispute::play::{Played, Side, Window};
use crate::dispute::prove::queue::{Backend, Queue};

/// A step's guest input and the statement a proof of it makes, which the guest computed natively from the input.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Step {
    /// The guest's input (`engine_core::guest::GuestInput::encode`).
    pub input: Vec<u8>,
    /// The statement's encoding, `abi.encode(StepStatement)`.
    pub statement: Vec<u8>,
}

/// A side's prover, and the step of each game it proves. Each step is stored with the hash of what it binds
/// (`binding`), so that a poll replays nothing while that stands. Each step is also stored with the chain's time after
/// which its game cannot use it, and is dropped after that time.
pub(crate) struct Prover {
    kind: Kind,
    steps: std::sync::Mutex<std::collections::BTreeMap<u64, Kept>>,
}

/// A game's step as the prover stores it: the hash of what the step binds, the chain's time after which the game
/// cannot use the step, and the step.
type Kept = (B256, u64, Arc<Step>);

/// What a side gives its prover beside its config.
#[derive(Default)]
pub(crate) struct ProverEnv<'a> {
    /// The delivered secrets, which only the trading server holds.
    pub secrets: Option<&'a Values>,
    /// The cloud prover's instances running, which the side's metrics serve.
    pub instances: Gauge,
}

/// How a prover proves.
enum Kind {
    /// The stand-in, signing for the stand-in verifier with a development key.
    StandIn(SigningKey),
    /// The release's guest, proving through the queue's backend.
    Release(Arc<Queue>),
}

impl std::fmt::Debug for Prover {
    /// Writes the address of the stand-in prover's key. The key itself is never written. For the release's prover, it
    /// writes that the release's guest proves.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.kind {
            Kind::StandIn(key) => {
                let address = Address::from(engine_core::eip712::address(key.verifying_key()).0);
                f.debug_struct("Prover").field("stand_in", &address).finish()
            }
            Kind::Release(_) => f.write_str("Prover { release }"),
        }
    }
}

impl Prover {
    /// Returns the stand-in prover, which signs with `key`.
    pub(crate) fn stand_in(key: SigningKey) -> Self {
        Self { kind: Kind::StandIn(key), steps: Default::default() }
    }

    /// Returns the release's prover, which proves through `backend`, at most `at_once` proofs at a time.
    pub(crate) fn release(backend: Arc<dyn Backend>, at_once: usize) -> Self {
        Self { kind: Kind::Release(Arc::new(Queue::new(backend, at_once))), steps: Default::default() }
    }

    /// Returns the prover that a side's config sets. That is the release's prover that `section` configures, or the
    /// stand-in that signs with the key in the file at `stand_in`, or none. A cloud prover reads its key and its gauge
    /// of instances from `env`. It starts its sweep, which deletes the instances that no proof of this run uses.
    /// Error cases:
    /// - both are set, or the release's prover can prove nothing (`ProverSection::check`)
    /// - the stand-in's key file cannot be read (`crate::dispute::stand_in`)
    /// - the cloud prover's HTTP client cannot be built
    pub(crate) fn configured(
        stand_in: Option<&std::path::Path>,
        section: Option<&ProverSection>,
        env: ProverEnv<'_>,
    ) -> anyhow::Result<Option<Self>> {
        match (stand_in, section) {
            (Some(_), Some(_)) => anyhow::bail!("a side proves with the release's prover or the stand-in, not both"),
            (Some(path), None) => crate::dispute::stand_in(path).map(Some),
            (None, Some(section @ ProverSection::Local(local))) => {
                section.check()?;
                let backend = Arc::new(local::Local::new(local));
                Ok(Some(Self::release(backend, local.at_once.get())))
            }
            (None, Some(section @ ProverSection::Cloud(settings))) => {
                section.check()?;
                let backend = cloud::Cloud::new(settings, cloud::Endpoints::google(), env.secrets, env.instances)?;
                if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                    runtime.spawn(backend.clone().sweep());
                }
                Ok(Some(Self::release(Arc::new(backend), settings.at_once.get())))
            }
            (None, None) => Ok(None),
        }
    }

    /// Advances the proof of `game`'s last step by one transaction. The transaction opens a session of the step's
    /// statement while `window` lets one open, has the session's verifier verify it, or decides the game by it. The
    /// release's prover first waits for its proof, and reports a proof that cannot finish in time (`release`).
    /// Error cases:
    /// - a read fails, or the step cannot be computed
    /// - a transaction is rejected for any reason but that another transaction made the same move
    /// - the release's prover failed to prove the step
    pub(crate) async fn prove(
        &self,
        side: &Side<'_>,
        (reads, sends): (&impl Reads, &impl Sends),
        game: u64,
        (state, challenge): (&GameState, &ChallengeState),
        window: Window,
    ) -> anyhow::Result<Played> {
        let bound = binding(state, challenge);
        let keep_until = window.closes_at.saturating_add(side.deployment.session_time);
        let compute = side.step(reads, sends, game, state, challenge);
        let step = self.kept((game, bound), (keep_until, reads.time()), compute).await?;
        let sessions = (side.deployment.proofs, side.deployment.session_time);
        match &self.kind {
            Kind::StandIn(key) => stand_in_move(key, (reads, sends), sessions, (game, &step.statement), window).await,
            Kind::Release(queue) => {
                let proving = release::Proving { queue, deployment: side.deployment, game, step: &step };
                proving.next_move((reads, sends), challenge.release, window).await
            }
        }
    }

    /// Returns the step of `game` stored for `bound`, the hash of what the step binds, or else `compute`'s, which it
    /// stores in its place until `keep_until`. A step is computed again whenever what it binds changes. Every step
    /// whose game can no longer use it at the chain's time `now` is dropped first.
    /// Error cases:
    /// - `compute` fails
    async fn kept(
        &self,
        (game, bound): (u64, B256),
        (keep_until, now): (u64, u64),
        compute: impl Future<Output = anyhow::Result<Step>>,
    ) -> anyhow::Result<Arc<Step>> {
        let kept = {
            let mut steps = self.steps.lock().expect("the steps' lock");
            steps.retain(|_, (_, until, _)| *until >= now);
            steps.get(&game).cloned()
        };
        if let Some((from, _, step)) = kept
            && from == bound
        {
            return Ok(step);
        }
        let step = Arc::new(compute.await?);
        self.steps.lock().expect("the steps' lock").insert(game, (bound, keep_until, Arc::clone(&step)));
        Ok(step)
    }
}

/// Makes the stand-in's move in `game`, whose statement is `statement`. The move opens a session, signs for the
/// stand-in verifier, or decides the game. An opening must land by the end of the proof window. A signature or a
/// decision must land by the end of its session's time.
/// Error cases:
/// - a read fails, or a transaction is rejected for any reason but that another transaction made the same move
async fn stand_in_move(
    key: &SigningKey,
    (reads, sends): (&impl Reads, &impl Sends),
    sessions: (Address, u64),
    (game, statement): (u64, &[u8]),
    window: Window,
) -> anyhow::Result<Played> {
    let proofs = sessions.0;
    let opens = (window.opens, 0, None);
    let (next, verified_by) = next(reads, sessions, (game, keccak256(statement)), opens, Verified::Open).await?;
    match next {
        Next::Wait => Ok(Played::Waiting),
        Next::Open => {
            info!(game, "opening a verification session of the last step");
            let call = openSessionCall { game: U256::from(game), statement: statement.to_vec().into() };
            send((sends, window.closes_at), proofs, "open session", call).await
        }
        Next::Verify { verifier, session, .. } => {
            let digest = reads.view(verifier, proofDigestCall { session }).await?;
            let signature = sign(key, digest);
            send((sends, verified_by), verifier, "verify", stepCall { session, signature }).await
        }
        Next::Decide(session) => {
            info!(game, session = %session, "deciding the game by its verified proof");
            let call = decideCall { session, statement: statement.to_vec().into() };
            send((sends, verified_by), proofs, "decide", call).await
        }
    }
}

/// Returns the stand-in's signature over `digest`, as r, s, and a v of 27 or 28.
fn sign(key: &SigningKey, digest: B256) -> alloy::primitives::Bytes {
    let (signature, recovery) = key.sign_prehash_recoverable(digest.as_slice());
    let mut bytes = signature.to_bytes().to_vec();
    bytes.push(27 + recovery.to_byte());
    bytes.into()
}

/// Returns the hash of what a statement of `state`'s last step binds of the game. That is the step, the command and its
/// timestamp, the input commitment, the claim agreed before the step, the challenge's release and both sides' lists. A
/// statement is computed again whenever any of them changes, since a reorganisation can change one and leave the lists
/// alone.
pub(crate) fn binding(state: &GameState, challenge: &ChallengeState) -> B256 {
    let tail = &state.tail;
    let step = (state.lo, state.commandSeq, state.stamp, tail.agreed.clone(), challenge.release);
    let input = (tail.inputRoot, state.inputLength, tail.inputSeal);
    let lists = (state.defenderListed, state.challengerListed, tail.defenderList, tail.challengerList);
    keccak256(alloy::sol_types::SolValue::abi_encode(&(step, input, lists)))
}

/// How a session's verifier says whether it verified a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verified {
    /// `verified(session)`, which the stand-in verifier answers to anyone.
    Open,
    /// The `verified` field of `sessions(session)`. `Sp1StepVerifier` answers `verified` only to the session's opener,
    /// which is the proofs contract, so a side reads the public record instead.
    Record,
}

/// The proof's next move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Next {
    /// Open a session of the statement.
    Open,
    /// Have `verifier` verify its session `session`, which is the proofs contract's session `id`.
    Verify { verifier: Address, session: U256, id: U256 },
    /// Decide the game by the proofs contract's session.
    Decide(U256),
    /// Nothing: no session to prove in, and none may open.
    Wait,
}

/// Returns the proof's next move in `game`, among the sessions of the statement hashing to `hash` that the proofs
/// contract at `proofs` lists for the game. A session is live while it is inside its `session_time`, and usable while
/// it has more than `min_left` seconds of that time left, enough for the side to feed it a whole proof.
///
/// The move decides the game by the oldest live session once that session has verified. `feeding` is the session
/// that the side has started feeding, if any. While that session is live, the move verifies it, or decides by it once
/// it has verified, however little time it has left, so that a slow feed is not started again in another session.
/// `min_left` applies only when the side chooses a session to start feeding.
///
/// Otherwise the move decides by the oldest usable session once that session has verified, and verifies it until
/// then, so that no session opened later draws the proof away from it. When no session is usable, the move opens a new
/// session. It opens one only while `opens` is set. Past the proof window, no session can open. The move then verifies
/// the oldest live session as a last chance. `verified` says how the verifier is asked whether a session has verified.
///
/// Sessions of other statements are listed apart and never read. The list runs in the order the sessions opened, so
/// each session is found by halving the list, in a number of reads that grows with the logarithm of the sessions
/// anyone opened.
///
/// With the move comes the time that the chosen session ends. A verification or decision in that session must land by
/// then. A move that opens a session or waits chooses no session, so its time is zero.
/// Error cases:
/// - a read fails
async fn next(
    reads: &impl Reads,
    (proofs, session_time): (Address, u64),
    (game, hash): (u64, B256),
    (opens, min_left, feeding): (bool, u64, Option<U256>),
    verified: Verified,
) -> anyhow::Result<(Next, Due)> {
    let game_id = U256::from(game);
    let count: U256 = reads.view(proofs, sessionCountOfCall { game: game_id, statement: hash }).await?;
    let count = u64::try_from(count).context("a session count past u64")?;
    let now = reads.time();
    let live = first_session(reads, (proofs, game_id, hash, count), |opened| now < opened.saturating_add(session_time));
    let Some((id, session)) = live.await? else { return Ok((if opens { Next::Open } else { Next::Wait }, 0)) };
    let ends = |session: &ProofSession| session.openedAt.saturating_add(session_time);
    if session_verified(reads, &session, verified).await? {
        return Ok((Next::Decide(id), ends(&session)));
    }
    if let Some(fed) = feeding {
        let fed_session = match fed == id {
            true => session.clone(),
            false => reads.view(proofs, sessionOfCall { session: fed }).await?,
        };
        if now < fed_session.openedAt.saturating_add(session_time) {
            // The oldest live session was read as not verified above.
            let fed_ends = ends(&fed_session);
            if fed != id && session_verified(reads, &fed_session, verified).await? {
                return Ok((Next::Decide(fed), fed_ends));
            }
            let verify = Next::Verify { verifier: fed_session.verifier, session: fed_session.verifierSession, id: fed };
            return Ok((verify, fed_ends));
        }
    }
    // With no time to keep, the oldest live session is the oldest usable one.
    let usable = |opened: u64| now.saturating_add(min_left) < opened.saturating_add(session_time);
    let found = match min_left {
        0 => Some((id, session.clone())),
        _ => first_session(reads, (proofs, game_id, hash, count), usable).await?,
    };
    let (target_id, target) = match found {
        Some((usable_id, usable)) if usable_id != id && session_verified(reads, &usable, verified).await? => {
            return Ok((Next::Decide(usable_id), ends(&usable)));
        }
        Some(usable) => usable,
        None if opens => return Ok((Next::Open, 0)),
        None => (id, session),
    };
    let verify = Next::Verify { verifier: target.verifier, session: target.verifierSession, id: target_id };
    Ok((verify, ends(&target)))
}

/// Returns the first session, with its id, among the `count` sessions of the statement hashing to `hash` that the
/// proofs contract lists for `game`, whose opening time `keeps` accepts. `keeps` must accept every session after one
/// it accepts. A test of whether enough of a session's time is left meets this rule, since the list runs in the order
/// the sessions opened.
/// Error cases:
/// - a read fails
async fn first_session(
    reads: &impl Reads,
    (proofs, game, hash, count): (Address, U256, B256, u64),
    keeps: impl Fn(u64) -> bool,
) -> anyhow::Result<Option<(U256, ProofSession)>> {
    let (mut lo, mut hi, mut first) = (0, count, None);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let id = reads.view(proofs, sessionAtCall { game, statement: hash, index: U256::from(mid) }).await?;
        let session = reads.view(proofs, sessionOfCall { session: id }).await?;
        if keeps(session.openedAt) {
            (hi, first) = (mid, Some((id, session)));
        } else {
            lo = mid + 1;
        }
    }
    Ok(first)
}

/// Returns whether `session`'s verifier has verified it, asked in the way `verified` names.
/// Error cases:
/// - a read fails
async fn session_verified(reads: &impl Reads, session: &ProofSession, verified: Verified) -> anyhow::Result<bool> {
    let (verifier, at) = (session.verifier, session.verifierSession);
    Ok(match verified {
        Verified::Open => reads.view(verifier, verifiedCall { session: at }).await?,
        Verified::Record => {
            reads.view(verifier, crate::dispute::contract::sp1::sessionsCall { session: at }).await?.verified
        }
    })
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
