//! The defender's work in flight: each game's play, each reserved defence's opening and the pass that settles the open
//! challenges, every one a task of its own, so a poll starts them and never waits for one, a game that comes due while
//! another replays or a send lands plays at once, and no game waits behind the poll's sends. A task pins its block with
//! a reader of its own, so tasks wait for no one's read session; as many run at once as there are readers, the openings
//! first, then the games waiting longest, so more games than readers each get their turn. Their sends go from the one
//! relayer in deadline order, each waiting to land while the next is sent (`DeadlineSends`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use alloy::primitives::{Address, U256};
use alloy::sol_types::SolCall;
use anyhow::{Context, ensure};
use tokio::task::{Id, JoinSet};
use tracing::{error, info, warn};

use crate::dispute::chain::{Due, Reads, Sends, Submits};
use crate::dispute::claims::LogClaims;
use crate::dispute::contract::{
    GameState, SLOTS, defendReservedCall, gameAtCall, reservedDigestCall, takeOverCall, takeOverDigestCall,
    takenOverAtCall,
};
use crate::dispute::defend::stall::move_of;
use crate::dispute::defend::{DeadlineSends, reserved_digest, take_over_digest};
use crate::dispute::play::{Deployment, Played, Side};
use crate::dispute::prove::Prover;
use crate::standby_key::chain::StandbyChain;
use crate::tee::EnclaveKey;

/// What a play needs, shared with every play.
pub(crate) struct Shared<S> {
    pub deployment: Deployment,
    pub claims: Arc<LogClaims>,
    pub prover: Option<Arc<Prover>>,
    pub sends: Arc<DeadlineSends<S>>,
}

impl<S> Shared<S> {
    /// This side as the defender plays it, proving with its prover and publishing nothing itself.
    pub(crate) fn side(&self) -> Side<'_> {
        Side { deployment: self.deployment, claims: &self.claims, prover: self.prover.as_deref(), publishes: false }
    }
}

impl<S> Clone for Shared<S> {
    fn clone(&self) -> Self {
        let (claims, prover, sends) = (self.claims.clone(), self.prover.clone(), self.sends.clone());
        Self { deployment: self.deployment, claims, prover, sends }
    }
}

/// What a finished task did: a play of a game; an opening of a reserved defence, and the play right after it once it
/// opened; or the settling pass, each challenge's outcome. An opening gives the block it landed in, or nothing for a
/// take-over the game refused because the holder moved first or another account took the defence.
pub(crate) enum Did {
    Moved(anyhow::Result<Played>),
    Opened(anyhow::Result<Option<u64>>, Option<anyhow::Result<Played>>),
    Settled(Vec<(u64, anyhow::Result<Played>)>),
}

/// A finished task of challenge `id`, or of `SETTLING`: what it did, and the block each move it sent landed in, by game.
pub(crate) struct Play {
    pub id: u64,
    pub did: Did,
    pub landed: BTreeMap<u64, u64>,
}

pub(in crate::dispute::defend) mod after;
pub(in crate::dispute::defend) mod computed;

/// The id the settling pass is in flight under, which names no challenge.
pub(crate) const SETTLING: u64 = u64::MAX;

/// The tasks in flight, by task, the challenge each works on, and the readers no task holds.
pub(crate) struct Plays<C> {
    /// Each play, with the reader it pinned with, which goes back to `readers` when it finishes.
    tasks: JoinSet<(Play, C)>,
    flying: BTreeMap<Id, u64>,
    readers: Vec<C>,
    /// When each challenge's game last started a play, counted in plays started: the one waiting longest goes first.
    turns: BTreeMap<u64, u64>,
    started: u64,
}

impl<C: StandbyChain + Send + 'static> Plays<C> {
    /// No play in flight, with `readers` to pin blocks with, as many plays at once.
    pub(crate) fn new(readers: Vec<C>) -> Self {
        Self { tasks: JoinSet::new(), flying: BTreeMap::new(), readers, turns: BTreeMap::new(), started: 0 }
    }

    /// Starts the plays of `games`, each a challenge with the block its reserved game's last move landed in, while a
    /// reader is free: those never started first, then those whose last play started earliest, so every game waiting
    /// gets a turn however many there are.
    pub(crate) fn start_fairly<S: Submits + 'static>(&mut self, mut games: Vec<(u64, Option<u64>)>, shared: &Shared<S>)
    where
        for<'a> C::Block<'a>: Send,
    {
        // A game no longer playing keeps no turn.
        let playing: BTreeSet<u64> = games.iter().map(|(id, _)| *id).chain(self.flying.values().copied()).collect();
        self.turns.retain(|id, _| playing.contains(id));
        games.retain(|(id, _)| !self.flying(*id));
        games.sort_by_key(|(id, _)| (self.turns.get(id).copied(), *id));
        for (id, landed) in games {
            if !self.start(id, landed, shared) {
                break;
            }
        }
    }

    /// Whether challenge `id`'s game is in flight.
    pub(crate) fn flying(&self, id: u64) -> bool {
        self.flying.values().any(|flying| *flying == id)
    }

    /// The plays that finished since the last call, their readers free again. A play that panicked is logged and its
    /// reader lost, as its task held it.
    pub(crate) fn finished(&mut self) -> Vec<Play> {
        let mut finished = Vec::new();
        while let Some(joined) = self.tasks.try_join_next_with_id() {
            match joined {
                Ok((task, (play, reader))) => {
                    self.flying.remove(&task);
                    self.readers.push(reader);
                    finished.push(play);
                }
                Err(e) => {
                    let id = self.flying.remove(&e.id());
                    error!(challenge = id, "a replay dispute play stopped: {e}");
                }
            }
        }
        finished
    }

    /// Starts challenge `id`'s reserved game's play, `landed` the block its last move landed in, unless work on it is in
    /// flight or no reader is free, when a later poll starts it; whether it started.
    pub(crate) fn start<S: Submits + 'static>(&mut self, id: u64, landed: Option<u64>, shared: &Shared<S>) -> bool
    where
        for<'a> C::Block<'a>: Send,
    {
        let game = id * SLOTS;
        let shared = shared.clone();
        self.launch(id, move |reader: C| async move {
            let mut landed: BTreeMap<u64, u64> = landed.map(|block| (game, block)).into_iter().collect();
            let played = async {
                let block = reader.latest().await?;
                shared.side().play_after(&block, shared.sends.as_ref(), game, &mut landed).await
            }
            .await;
            (Play { id, did: Did::Moved(played), landed }, reader)
        })
    }

    /// Starts the opening of challenge `id`'s reserved defence under `key`, due by `due`, or with `from` its take-over
    /// from that defender. Its play starts once the relayer holds it. A take-over first computes the move that `from`
    /// owes. It sends that move only when a read after the take-over shows the relayer holding the defence in the move
    /// the computation was for (`after::outcome`). Nothing starts while work on it is in flight or no reader is free.
    /// Returns whether it started.
    pub(crate) fn start_opening<S: Submits + 'static>(
        &mut self,
        (id, due, from): (u64, Due, Option<Address>),
        key: Arc<EnclaveKey>,
        shared: &Shared<S>,
    ) -> bool
    where
        for<'a> C::Block<'a>: Send,
    {
        let (game, game_contract) = (id * SLOTS, shared.deployment.game);
        let shared = shared.clone();
        self.launch(id, move |reader: C| async move {
            let mut computed = None;
            let opened = async {
                let block = reader.latest().await?;
                let Some(from) = from else { return open_reserved(&shared, &block, &key, (id, due)).await.map(Some) };
                // The move is computed before the take-over is sent. A holder that makes its move meanwhile keeps its
                // defence, and otherwise the relayer's move follows the take-over at once.
                let stalled = game_at(&block, game_contract, game).await?;
                let stalled = move_of(&stalled);
                computed = computed::holders_move(&shared.side(), (&block, &shared.sends), (game, from, due)).await;
                drop(block);
                let block = reader.latest().await?;
                // A move computed for a game that has moved on, or one now due, is dropped: the play after the
                // take-over, if it lands, computes the move again.
                let now = game_at(&block, game_contract, game).await?;
                if !computed::still_owed((stalled, due), &now, from, block.time()) {
                    computed = None;
                }
                let taken = take_over(&shared, &block, &key, (id, due), from).await;
                drop(block);
                let relayer = shared.sends.sender();
                let landed = taken.as_ref().ok().copied();
                let after = after::read_after(&reader, (game_contract, game), (landed, relayer)).await;
                if let (Some(landed), Err(e)) = (landed, &after) {
                    warn!(challenge = id, landed, "no read after the take-over: its move is computed again: {e:#}");
                }
                // A refusal the game explains pages nothing. Any other refusal is a failure, including one past the
                // move's due with the move unmade, and one whose game the defence then lost.
                let outcome = after::outcome(taken, after, (stalled, due, from), relayer);
                if !outcome.owed {
                    computed = None;
                }
                outcome.opened
            }
            .await;
            // The game is read afresh once it opened, as a play of it reads it; the opening is no move of the game.
            let mut landed = BTreeMap::new();
            let played = match (&opened, computed) {
                (Ok(Some(_)), Some(computed)) => {
                    Some(computed::send(&shared.sends, computed, (game, &mut landed)).await)
                }
                (Ok(Some(_)), None) => {
                    let sends = shared.sends.as_ref();
                    let side = shared.side();
                    Some(async { side.play_after(&reader.latest().await?, sends, game, &mut landed).await }.await)
                }
                (Ok(None) | Err(_), _) => None,
            };
            (Play { id, did: Did::Opened(opened, played), landed }, reader)
        })
    }

    /// Starts the settling pass over `open`, the open challenges, each closed or settled once it can be, unless one is in
    /// flight or no reader is free; whether it started.
    pub(crate) fn start_settling<S: Submits + 'static>(&mut self, open: Vec<u64>, shared: &Shared<S>) -> bool
    where
        for<'a> C::Block<'a>: Send,
    {
        let shared = shared.clone();
        self.launch(SETTLING, move |reader: C| async move {
            let mut settled = Vec::new();
            match reader.latest().await {
                Ok(block) => {
                    let side = shared.side();
                    for id in open {
                        // One challenge's failed settlement is its own: the pass goes on to the next.
                        settled.push((id, side.settle(&block, shared.sends.as_ref(), id).await));
                    }
                }
                Err(e) => settled.push((SETTLING, Err(e))),
            }
            (Play { id: SETTLING, did: Did::Settled(settled), landed: BTreeMap::new() }, reader)
        })
    }

    /// Runs `task` on a free reader as work on `id`, unless work on `id` is in flight or no reader is free; whether it
    /// started.
    fn launch<F, Fut>(&mut self, id: u64, task: F) -> bool
    where
        F: FnOnce(C) -> Fut,
        Fut: std::future::Future<Output = (Play, C)> + Send + 'static,
    {
        if self.flying(id) {
            return false;
        }
        let Some(reader) = self.readers.pop() else { return false };
        let handle = self.tasks.spawn(task(reader));
        self.flying.insert(handle.id(), id);
        self.started += 1;
        self.turns.insert(id, self.started);
        true
    }

    /// Waits for every play in flight to finish, for a test that reads what they did.
    #[cfg(test)]
    pub(crate) async fn settle_all(&mut self) -> Vec<Play> {
        let mut finished = Vec::new();
        while let Some(joined) = self.tasks.join_next_with_id().await {
            let (task, (play, reader)) = joined.expect("a play panicked");
            self.flying.remove(&task);
            self.readers.push(reader);
            finished.push(play);
        }
        finished
    }
}

/// Opens challenge `id`'s reserved defence from the relayer under `key`, while its slot is empty. The reserved defence
/// posts no bond. It must land by `due`, the end of the challenge's first move's time. Returns the block the defence
/// landed in. The key signs only the digest the node's own terms give, which the game's must match.
/// Error cases:
/// - a read fails, the game's digest is another, the key cannot sign, or the send fails or is refused
pub(crate) async fn open_reserved<S: Submits>(
    shared: &Shared<S>,
    block: &impl Reads,
    key: &EnclaveKey,
    (id, due): (u64, Due),
) -> anyhow::Result<u64> {
    let game = shared.deployment.game;
    let relayer = shared.sends.sender();
    let digest = reserved_digest(&shared.deployment, id, relayer);
    let read = block.view(game, reservedDigestCall { id: U256::from(id), defender: relayer }).await?;
    ensure!(read == digest, "the game's reserved digest {read} is not {digest}, which its terms give: not signed");
    let signed = key.sign_hybrid(digest.0)?;
    let signature: alloy::primitives::Bytes = signed.ecdsa.parse().context("the ECDSA half")?;
    let pq = engine_wire::decode_pq_signature(&signed.pq).context("the ML-DSA half")?;
    let call = defendReservedCall { id: U256::from(id), signature, pqSignature: pq.into() };
    // A send returns once its transaction landed and succeeded, which opened the slot for the relayer.
    let landed = shared.sends.send(game, call.abi_encode(), due).await.context("opening the reserved defence")?;
    info!(challenge = id, "opened the reserved defence");
    Ok(landed)
}

/// Returns the state of `game`, the game contract `contract`'s game, at `block`.
/// Error cases:
/// - the read fails
async fn game_at(block: &impl Reads, contract: Address, game: u64) -> anyhow::Result<GameState> {
    Ok(GameState::from(block.view(contract, gameAtCall { game: U256::from(game) }).await?))
}

/// Takes challenge `id`'s reserved defence over from `from`, another holder of the key that left its move unmade, to
/// the relayer under `key`. It must land by `due`, the end of the move's time. Returns the block it landed in. The key
/// signs only the digest the node's own terms give, which the game's must match.
/// Error cases:
/// - as `open_reserved`
pub(crate) async fn take_over<S: Submits>(
    shared: &Shared<S>,
    block: &impl Reads,
    key: &EnclaveKey,
    (id, due): (u64, Due),
    from: Address,
) -> anyhow::Result<u64> {
    let (game, reserved) = (shared.deployment.game, id * SLOTS);
    let relayer = shared.sends.sender();
    let last = block.view(game, takenOverAtCall { game: U256::from(reserved) }).await?;
    let digest = take_over_digest(&shared.deployment, reserved, (from, relayer), last);
    let read = block.view(game, takeOverDigestCall { game: U256::from(reserved), from, to: relayer }).await?;
    ensure!(read == digest, "the game's take-over digest {read} is not {digest}, which its terms give: not signed");
    let signed = key.sign_hybrid(digest.0)?;
    let signature: alloy::primitives::Bytes = signed.ecdsa.parse().context("the ECDSA half")?;
    let pq = engine_wire::decode_pq_signature(&signed.pq).context("the ML-DSA half")?;
    let call = takeOverCall { game: U256::from(reserved), to: relayer, signature, pqSignature: pq.into() };
    let landed = shared.sends.send(game, call.abi_encode(), due).await.context("taking over the reserved defence")?;
    info!(challenge = id, from = %from, "took the reserved defence over");
    Ok(landed)
}
