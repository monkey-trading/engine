//! The trading server's defence of its own checkpoints (`[replay_dispute]`), for the process's life: while a member
//! follows as well as while it holds a turn. Every `poll_interval` it reads the game at the latest block the custody
//! quorum agrees on: the challenges opened since its last read, and again each it read until its first move has passed
//! (`cursor`), final or not, so a run that takes the key finds the challenges whose reserved defence can still open.
//! While the process holds the turn (`KeyHeld`), for each open challenge of a checkpoint its key signed, under the
//! challenged epoch, it opens the challenge's reserved defence, authorized by both halves of its key over the digest
//! its own terms give, which the game's must match, from its relayer, for gas alone: the reserved defence posts no
//! bond. Another account may hold a reserved defence, such as another holder of the key whose process stopped. When
//! that holder leaves a move unmade for half the move's time, the node takes the defence over
//! (`ReplayDispute.takeOver`) under the same key, once a move. It computes the move first, and sends it as soon as the
//! take-over lands. Every open challenge stays watched until it ends, so a run that takes the key late still finds such
//! a defence. Whoever holds the turn, it plays each defence its relayer
//! holds from its own log (`play`), which only that relayer may move, and closes or settles each challenge whose
//! checkpoint no longer stands or whose games have ended. The `[availability]` responder publishes any command a
//! challenger asks for.
//!
//! Nothing it learns from a read is kept past a read that contradicts it: the reserved slot is read at every poll, and
//! a defence or move it sent is taken as made only until a read at or past the block it landed in shows otherwise.
//! Warning `replay_challenged` names each open challenge of its checkpoints while it holds the turn. It ends once a
//! final block holds the challenge ended, or the turn passes. Critical `replay_defence_failed` names a challenge whose
//! reserved defence a poll could not open or take over. Critical `replay_move_failed` names one whose defence's move
//! the chain refused at two reads in a row, or that came due unmade. Critical `replay_defence_lost` names, once, one
//! whose defence ended against the node (`crate::dispute::alerts`). That includes a defence that ended while the
//! process was down, within `LOST_REACH` of its challenge's opening.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use alloy::primitives::{Address, U256};
use anyhow::Context;
use tokio::sync::watch;
use tokio::time::{MissedTickBehavior, interval};
use tracing::{debug, error, info, warn};

use crate::dispute::alerts::{Alert, MoveAlerts, in_lost_reach};
use crate::dispute::chain::{Reads, Sends, Submits};
use crate::dispute::claims::LogClaims;
use crate::dispute::contract::{
    GameState, OPEN, SLOTS, challengeCountCall, challengeOfCall, checkpointSignerCall, gameAtCall, signerAtEpochCall,
    signerEpochCall,
};
use crate::dispute::cursor::{Cursor, past_first_move};
use crate::dispute::play::{Deployment, Played, Side};
use crate::dispute::prove::Prover;
use crate::standby_key::chain::StandbyChain;
use crate::tee::EnclaveKey;
pub(crate) use digests::{reserved_digest, take_over_digest, take_over_typed_hashes};
use plays::{Did, Play, Plays, Shared};
pub(crate) use sends::DeadlineSends;
use stall::takes_over;

mod digests;
mod plays;
mod sends;
mod stall;

/// The most new challenges one poll reads.
const NEW_PER_POLL: u64 = 64;
/// The most games that play at once, each with a reader of its own: more than the cores a trading server has.
pub(crate) const PLAYS_AT_ONCE: usize = 16;

/// The enclave key while this process holds a turn: the key a run serves under, set for as long as it serves and
/// empty while a member follows, which the defender, living for the process's life, opens reserved defences under.
pub(crate) struct KeyHeld(watch::Sender<Option<Arc<EnclaveKey>>>);

impl Default for KeyHeld {
    fn default() -> Self {
        Self(watch::channel(None).0)
    }
}

impl KeyHeld {
    /// What the defender reads the key from.
    pub(crate) fn subscribe(&self) -> watch::Receiver<Option<Arc<EnclaveKey>>> {
        self.0.subscribe()
    }

    /// A task that holds `key` from its first poll until it is dropped, as a run's tasks are when the run ends.
    pub(crate) fn hold(
        &self,
        key: Arc<EnclaveKey>,
    ) -> impl Future<Output = (&'static str, anyhow::Result<()>)> + use<> {
        /// Empties the slot when dropped.
        struct Held(watch::Sender<Option<Arc<EnclaveKey>>>);
        impl Drop for Held {
            fn drop(&mut self) {
                self.0.send_replace(None);
            }
        }
        let sender = self.0.clone();
        async move {
            sender.send_replace(Some(key));
            let _held = Held(sender);
            std::future::pending::<()>().await;
            ("replay dispute key", Ok(()))
        }
    }
}

/// The defender: what it reads and sends, its log, the key while the process holds a turn, and the challenges it
/// watches.
pub(crate) struct Defender<C, S> {
    pub chain: C,
    pub key: watch::Receiver<Option<Arc<EnclaveKey>>>,
    pub poll_interval: Duration,
    /// The terms, the log, the prover and the relayer's sends, which every play shares.
    shared: Shared<S>,
    /// Its place in the game's challenges.
    cursor: Cursor,
    watched: Watched,
    /// The plays in flight.
    plays: Plays<C>,
}

/// The challenges a defender watches and what it alerts on.
#[derive(Default)]
struct Watched {
    /// The challenges watched, by id: every open challenge, and each whose reserved defence the relayer holds. Each has
    /// the block the relayer's defence landed in, while no read at or past it has shown it.
    open: BTreeMap<u64, Option<u64>>,
    /// The block each of its defences' last moves landed in, by game.
    landed: BTreeMap<u64, u64>,
    /// The challenges alerted on, with the seq each names, which its alert's end names too.
    alerted: BTreeMap<u64, u64>,
    /// The challenges whose reserved defence a poll could not open or take over, alerted on.
    failed: BTreeSet<u64>,
    /// The challenges whose defence's move was refused or missed, alerted on.
    moves: MoveAlerts,
}

impl Watched {
    /// Stops watching challenge `id`, resolving its alerts.
    fn forget(&mut self, id: u64) {
        if self.open.remove(&id).is_none() {
            return;
        }
        self.landed.remove(&(id * SLOTS));
        self.resolve(id, "the replay challenge has ended");
    }

    /// Resolves challenge `id`'s alerts, as `why` says.
    fn resolve(&mut self, id: u64, why: &str) {
        if let Some(seq) = self.alerted.remove(&id) {
            info!(alert_resolved = "replay_challenged", challenge = id, seq, "{why}");
        }
        if self.failed.remove(&id) {
            info!(alert_resolved = "replay_defence_failed", challenge = id, "{why}");
        }
        if self.moves.forget(id) {
            info!(alert_resolved = "replay_move_failed", challenge = id, "{why}");
        }
    }

    /// Ends the alerts the process raised while it held the turn: the member that holds it now watches its challenges.
    fn turn_passed(&mut self) {
        for (id, seq) in std::mem::take(&mut self.alerted) {
            info!(alert_resolved = "replay_challenged", challenge = id, seq, "this node no longer holds the turn");
        }
        for id in std::mem::take(&mut self.failed) {
            info!(alert_resolved = "replay_defence_failed", challenge = id, "this node no longer holds the turn");
        }
    }
}

impl<C: StandbyChain + Send + 'static, S: Submits + 'static> Defender<C, S>
where
    for<'a> C::Block<'a>: Send,
{
    /// A defender reading `chain`, its plays pinning their blocks with `readers`, as many at once, and sending through
    /// `sends`.
    pub(crate) fn new(
        (chain, readers): (C, Vec<C>),
        sends: S,
        deployment: Deployment,
        key: watch::Receiver<Option<Arc<EnclaveKey>>>,
        claims: LogClaims,
        (prover, poll_interval): (Option<Prover>, Duration),
    ) -> Self {
        let (claims, prover, sends) = (Arc::new(claims), prover.map(Arc::new), Arc::new(DeadlineSends::new(sends)));
        Self {
            chain,
            key,
            poll_interval,
            shared: Shared { deployment, claims, prover, sends },
            cursor: Cursor::default(),
            watched: Watched::default(),
            plays: Plays::new(readers),
        }
    }

    /// Polls the game every `poll_interval`, for the process's life; a failed poll is logged and tried again.
    pub(crate) async fn run(mut self) -> anyhow::Result<()> {
        let mut tick = interval(self.poll_interval);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            if let Err(e) = self.poll().await {
                warn!("replay dispute poll failed: {e:#}");
            }
        }
    }

    /// One poll: reads the challenges due, defends those of the checkpoints of the key held, and plays each defence the
    /// relayer holds.
    /// Error cases:
    /// - the block cannot be agreed, or a read or a move fails
    pub(crate) async fn poll(&mut self) -> anyhow::Result<()> {
        let game = self.shared.deployment.game;
        let key = self.key.borrow().clone();
        if key.is_none() {
            self.watched.turn_passed();
        }
        // Which watched challenges the final block holds ended is read, and the block let go, before the latest is
        // pinned: a block holds its reader's session, so a reader pins one at a time. A final block that cannot be read
        // ends nothing.
        let final_ended = match self.chain.finalized().await {
            Ok(finalized) => {
                let mut ended = BTreeSet::new();
                for &id in self.watched.open.keys() {
                    if let Ok(read) = finalized.view(game, challengeOfCall { id: U256::from(id) }).await
                        && read.status > OPEN
                    {
                        ended.insert(id);
                    }
                }
                ended
            }
            Err(e) => {
                debug!("no final block to let ended challenges go by: {e:#}");
                BTreeSet::new()
            }
        };
        let block = self.chain.latest().await?;
        // A move that cannot be computed pages once it has failed for a quarter of a move's time.
        let patience = (block.time(), self.shared.deployment.move_time / 4);
        take_plays(&mut self.plays, &mut self.watched, patience);
        let count =
            u64::try_from(block.view(game, challengeCountCall {}).await?).context("a challenge count past u64")?;
        for id in self.cursor.gone(count) {
            self.watched.forget(id);
        }
        let relayer = self.shared.sends.sender();
        for id in self.cursor.due(count, NEW_PER_POLL) {
            // Counted read only once read, so a failed read is made again at the next poll.
            let challenge = block.view(game, challengeOfCall { id: U256::from(id) }).await?;
            let reserved = block.view(game, gameAtCall { game: U256::from(id * SLOTS) }).await?;
            let watched = self.watched.open.contains_key(&id);
            // A defence the relayer holds is watched whoever holds the turn: played while it plays, and reported if it
            // ended against the node, as it may have while the process was down, unless that was long ago. Every open
            // challenge is watched until it ends, so a run that takes the key later finds a defence to take over, and
            // a defence handed to the relayer after its first move plays.
            let recent = in_lost_reach(challenge.openedAt, block.time());
            let held = reserved.head.defender == relayer && (challenge.status == OPEN || watched || recent);
            // A challenge watched before is kept until a final block holds it ended, which a reorganisation can undo
            // until then.
            if held || challenge.status == OPEN || watched {
                self.watched.open.entry(id).or_insert(None);
            } else {
                self.watched.forget(id);
            }
            // Read again until its first move has passed, final or not: the reserved slot can open until then, and a
            // run that takes the key meanwhile must find it.
            let first_move = (challenge.openedAt, self.shared.deployment.move_time);
            self.cursor.read(id, past_first_move(first_move, block.time()));
        }
        // The open challenges whose reserved defence the relayer holds, to play, those whose empty slot the key opens,
        // and every open one, to settle.
        let (mut plays, mut openings, mut open) = (Vec::new(), Vec::new(), Vec::new());
        for (id, landed) in self.watched.open.clone() {
            let challenge = block.view(game, challengeOfCall { id: U256::from(id) }).await?;
            let reserved = id * SLOTS;
            let state = GameState::from(block.view(game, gameAtCall { game: U256::from(reserved) }).await?);
            let holds = state.defender == relayer;
            if challenge.status != OPEN {
                // A defence of the node's that ended against it is reported before the challenge is let go.
                if holds {
                    let side = Side {
                        deployment: self.shared.deployment,
                        claims: &self.shared.claims,
                        prover: None,
                        publishes: false,
                    };
                    let played = side.play(&block, self.shared.sends.as_ref(), reserved).await;
                    record_move(&mut self.watched.moves, id, patience, played);
                }
                // Let go only once a final block holds the end, which a reorganisation can still undo at the latest.
                if final_ended.contains(&id) {
                    self.watched.forget(id);
                }
                continue;
            }
            let signed = self.signed(&block, key.as_deref(), challenge.epoch).await?;
            // A defence sent and not yet shown by a read at or past its block is kept, as the read says nothing of it.
            let pending = landed.is_some_and(|landed| block.number() < landed);
            if !signed && !holds && !pending {
                // Neither the turn's checkpoint nor the relayer's defence, for now. The challenge stays watched while it
                // stays open, and its alerts are another member's to raise.
                self.watched.resolve(id, "this node neither holds the key for the challenge nor defends it");
                continue;
            }
            if let (true, Some(key)) = (signed, &key) {
                if self.watched.alerted.insert(id, challenge.seq).is_none() {
                    warn!(
                        alert = "replay_challenged",
                        challenge = id,
                        seq = challenge.seq,
                        "a checkpoint of this node's is challenged"
                    );
                }
                if holds {
                    self.watched.open.insert(id, None);
                    resolve_defence(&mut self.watched.failed, id, "the relayer");
                } else if !state.defender.is_zero() {
                    // Another account holds the slot. It is another key holder's relayer, or an account that the named
                    // member's admin pair handed the defence to. That account's process plays the defence while it
                    // runs. If that process stopped, its move goes unmade. Once half the move's time has passed, this
                    // node takes the defence over under the key.
                    let defender = state.defender;
                    if !pending && takes_over(&block, &self.shared.deployment, (reserved, &state)).await? {
                        warn!(challenge = id, %defender, "the reserved defence's move is unmade: taking it over");
                        openings.push((id, state.due, Some(defender), key.clone()));
                    } else if !(stall::owes(&state) && block.time() >= state.due) && !stall::lost(&state) {
                        // A move left unmade past its due loses the game, and so does a game the defence lost, so the
                        // alert stays until the challenge ends.
                        debug!(challenge = id, %defender, "another account defends the reserved slot");
                        resolve_defence(&mut self.watched.failed, id, "another account");
                    }
                } else if !pending
                    && !past_first_move((challenge.openedAt, self.shared.deployment.move_time), block.time())
                {
                    // Only within the first move's time, as no defence opens after it: then the challenge is only
                    // settled.
                    if landed.is_some() {
                        warn!(challenge = id, "a reorganisation took the reserved defence: opening it again");
                    }
                    let due = challenge.openedAt.saturating_add(self.shared.deployment.move_time);
                    openings.push((id, due, None, key.clone()));
                }
            }
            if holds {
                plays.push(id);
            }
            open.push(id);
        }
        // Each opening, each defence's play and the settling pass are tasks of their own, which this poll starts and
        // never waits for, so a game that comes due while another replays or a send lands plays at once; what a task
        // did is taken at the poll after it finishes. An opening that opened plays at once in its own task.
        for (id, due, from, key) in openings {
            self.plays.start_opening((id, due, from), key, &self.shared);
        }
        // The settling pass before the plays, so plays that wait never keep it from closing what another dispute struck
        // or ending what a party abandoned.
        if !open.is_empty() {
            self.plays.start_settling(open, &self.shared);
        }
        let games = plays.into_iter().map(|id| (id, self.watched.landed.get(&(id * SLOTS)).copied())).collect();
        self.plays.start_fairly(games, &self.shared);
        Ok(())
    }

    /// Waits for every task in flight and records what it did, for a test that reads it at once.
    #[cfg(test)]
    pub(crate) async fn settle_plays(&mut self) {
        let patience = (0, self.shared.deployment.move_time / 4);
        for play in self.plays.settle_all().await {
            record_play(&mut self.watched, play, patience);
        }
    }

    /// Whether `key`, the key held, authorizes the reserved defences of signer epoch `epoch`'s checkpoints at `block`:
    /// it signed them, or, that epoch ended, as a promotion ends it leaving its key with no one, it is the vault's signer
    /// in force (`ReplayDispute.defendReserved`). Never with no key held.
    /// Error cases:
    /// - a read fails
    async fn signed(&self, block: &impl Reads, key: Option<&EnclaveKey>, epoch: u64) -> anyhow::Result<bool> {
        let Some(key) = key else { return Ok(false) };
        let (vault, held) = (self.shared.deployment.vault, Address::from(key.address()));
        if block.view(vault, signerAtEpochCall { epoch }).await? == held {
            return Ok(true);
        }
        let current = block.view(vault, signerEpochCall {}).await?;
        Ok(current != epoch && block.view(vault, checkpointSignerCall {}).await? == held)
    }
}

/// Records in `watched` what each task in `plays` that finished did.
fn take_plays<C: StandbyChain + Send + 'static>(plays: &mut Plays<C>, watched: &mut Watched, patience: (u64, u64)) {
    for play in plays.finished() {
        record_play(watched, play, patience);
    }
}

/// Records in `watched` what a finished task did: a play's move, an opening and the play after it, or the settling
/// pass, whose failures are tried again by the next.
fn record_play(watched: &mut Watched, play: Play, patience: (u64, u64)) {
    watched.landed.extend(play.landed);
    match play.did {
        Did::Moved(played) => record_move(&mut watched.moves, play.id, patience, played),
        Did::Opened(opened, played) => {
            record_defence((&mut watched.open, &mut watched.failed), play.id, opened);
            if let Some(played) = played {
                record_move(&mut watched.moves, play.id, patience, played);
            }
        }
        Did::Settled(settled) => {
            for (id, outcome) in settled {
                match outcome {
                    Err(e) if id == plays::SETTLING => warn!("the settling pass could not read the chain: {e:#}"),
                    Err(e) => warn!(
                        challenge = id,
                        "settling the challenge failed, and is tried again at the next pass: {e:#}"
                    ),
                    Ok(_) => {}
                }
            }
        }
    }
}

/// Records in `open` and `failed` the outcome of an attempt to open challenge `id`'s reserved defence or take it over.
/// One that landed is open, with the block it landed in. A take-over the game refused because another account defends
/// resolves the alert. Any other outcome is left to the next poll under Critical `replay_defence_failed`.
fn record_defence(
    (open, failed): (&mut BTreeMap<u64, Option<u64>>, &mut BTreeSet<u64>),
    id: u64,
    opened: anyhow::Result<Option<u64>>,
) {
    let why = match opened {
        Ok(Some(landed)) => {
            open.insert(id, Some(landed));
            resolve_defence(failed, id, "the relayer");
            return;
        }
        Ok(None) => {
            resolve_defence(failed, id, "another account");
            return;
        }
        Err(e) => format!("{e:#}"),
    };
    if failed.insert(id) {
        error!(
            alert = "replay_defence_failed",
            challenge = id,
            "the reserved defence of a challenge of this node's checkpoint could not be opened or taken over: {why}"
        );
    } else {
        debug!(challenge = id, "the relayer still does not hold the reserved defence: {why}");
    }
}

/// Resolves challenge `id`'s `replay_defence_failed`, as `holder` now defends its reserved slot.
fn resolve_defence(failed: &mut BTreeSet<u64>, id: u64, holder: &str) {
    if failed.remove(&id) {
        info!(alert_resolved = "replay_defence_failed", challenge = id, "{holder} defends the reserved slot");
    }
}

/// Records in `moves` how a poll's play of challenge `id`'s reserved defence went: a move the chain refused at two
/// reads in a row, or one that came due unmade, under Critical `replay_move_failed`, resolved by the next move sent; the
/// game ended against the node under Critical `replay_defence_lost`, once; an error is logged.
fn record_move(moves: &mut MoveAlerts, id: u64, (now, patience): (u64, u64), played: anyhow::Result<Played>) {
    let played = match played {
        Ok(played) => played,
        Err(e) => {
            error!(challenge = id, "replay dispute move failed: {e:#}");
            let why = format!("its move could not be made: {e:#}");
            if let Alert::Raise(why) = moves.failed(id, now, patience, why) {
                error!(
                    alert = "replay_move_failed",
                    challenge = id,
                    "the reserved defence of this node's checkpoint failed: {why}"
                );
            }
            return;
        }
    };
    if let Played::Moved(what, _) = &played {
        info!(challenge = id, what, "replay dispute move sent");
    }
    match moves.record(id, &played) {
        Alert::Raise(why) => error!(
            alert = "replay_move_failed",
            challenge = id,
            "the reserved defence of this node's checkpoint failed: {why}"
        ),
        Alert::Resolve => info!(alert_resolved = "replay_move_failed", challenge = id, "the defence moved again"),
        Alert::Lost => error!(
            alert = "replay_defence_lost",
            challenge = id,
            "the reserved defence of this node's checkpoint ended against it: a challenger that wins every game strikes the checkpoint"
        ),
        Alert::Quiet => {}
    }
}

#[cfg(test)]
mod tests;
