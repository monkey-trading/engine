//! The watcher's part in replay disputes (`[dispute]`, `contracts/src/ReplayDispute.sol`). A checkpoint the vault holds
//! whose root its replay does not reach (`watch_root_mismatch`) is challenged once a posting, inside its window, with the
//! root and command prefix the watcher's copy reaches at its seq, once the copy stands at the claim the game would take
//! as agreed, the checkpoint's parent's: a checkpoint after a false one waits for the false one's challenge, which
//! holds it, and whose strike takes it too. With `defend`, a challenge of a checkpoint whose root and prefix the copy
//! reaches, from a parent it agrees with, is defended in one of its open slots while at least half the first move's time
//! is left, and the watcher publishes the command it opened a defence with when the challenger asks for it. The account
//! named bonds both. Each game of its challenges, and each defence it holds, is then played one move a poll from the
//! copy (`crate::dispute::play`), proven with the release's prover or, in development, the stand-in prover where one is
//! set, and each challenge settled once its games have ended.
//!
//! The disputes run on a task of their own (`DisputeTask`), so following and judging go on while they replay or wait
//! for a send. Each poll first brings the states its replays start from up to the copy (`crate::dispute::states`).
//! Before the first of those passes, the states start from the newest daily snapshot the vault vouches for, where one
//! passes its checks (`snapshot`), and the pass replays the copy only past it.
//!
//! The watcher reads at the latest agreed block, which a reorganisation may still replace: every challenge is read
//! again until it is settled (`crate::dispute::cursor`), and a challenge or defence it sent counts as made only until a
//! read at or past the block it landed in shows otherwise. Critical `watch_replay_move_failed` names a game whose move
//! of the watcher's the chain refused at two reads in a row or that came due unmade, and Critical
//! `watch_replay_game_lost`, once, a game that ended against the watcher (`crate::dispute::alerts`).

mod chain;
mod reads;
pub(crate) mod snapshot;
mod task;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use alloy::primitives::{Address, B256, U256};
use anyhow::Context;
use engine_core::types::AccountId;
use prometheus_client::metrics::gauge::Gauge;
use serde::Deserialize;
use tracing::{debug, error, info, warn};

use crate::custody::{BlockRef, WatchReader};
use crate::dispute::alerts::{Alert, MoveAlerts};
use crate::dispute::chain::Reads;
use crate::dispute::claims::LogClaims;
use crate::dispute::contract::{OPEN, SLOTS, challengeOfCall, gameAtCall};
use crate::dispute::cursor::Cursor;
use crate::dispute::play::{Deployment, Played, Side};
use crate::dispute::prove::{Prover, ProverEnv};
use crate::dispute::states::{Follower, States, Stopper};
use crate::log::CheckpointDomain;
use crate::watch::availability::Account;
pub(crate) use chain::{Pinned, Signed};
pub(crate) use snapshot::Snapshots;
pub(crate) use task::{DisputeTask, Poll};

/// How long a move's transaction is waited for.
const LAND_WAIT: Duration = Duration::from_secs(60);
/// The most new challenges one poll reads.
const READS_PER_POLL: u64 = 64;

/// `[dispute]` in the watcher's config: the `ReplayDispute` game, the account that bonds its challenges and defences,
/// whether it defends roots its copy reaches, and the release's prover, or the stand-in prover for a development
/// stack.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisputeWatch {
    pub contract: Address,
    /// A file holding the account's secp256k1 private key in hex, read once at the start and never logged: an account
    /// apart from every other the watcher sends from, funded with USDC for the bonds and ether for gas.
    pub key_file: PathBuf,
    /// Whether to defend a challenge of a checkpoint whose root and prefix the copy reaches.
    #[serde(default)]
    pub defend: bool,
    /// The release's prover, which proves the last step of each game the watcher plays. A watcher with neither this
    /// prover nor the stand-in proves nothing. A game of such a watcher that reaches its proof is then decided by the
    /// other side's proof. With no proof, the game ends inconclusive.
    #[serde(default)]
    pub prover: Option<crate::config::ProverSection>,
    /// A file holding, in hex, the development key whose signature the stand-in step verifier accepts for a proof. Only
    /// a development build accepts it, and never beside `prover`.
    #[serde(default)]
    pub stand_in_prover_key_file: Option<PathBuf>,
}

/// The copy the disputes play from until a poll names the follower's: the opened follower's, `follower`, else the
/// copy's directory under the data directory `dir`, which `Following::open` opens, so a run whose follower stops before
/// its first poll still plays the games it holds.
pub(crate) fn opening_copy(follower: Option<PathBuf>, dir: &Path) -> PathBuf {
    follower.unwrap_or_else(|| dir.join(crate::watch::COPY_DIR))
}

/// A checkpoint posting: its seq, signer epoch and posting time. One posted again at its seq is another.
type Posting = (u64, u64, u64);

/// What the watcher knows of a posting it judged false.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Known {
    /// Its challenge of the posting, read at this id.
    Read(u64),
    /// Its challenge of the posting landed in this block, which no read has reached yet.
    Landed(u64),
    /// The copy reaches the posting's root after all, or its window passed unchallenged: nothing is sent.
    Done,
}

/// The watcher's disputes: its account and prover, the game's terms once read, and the challenges it plays.
pub(crate) struct Disputes {
    /// Shared with each poll's sends, which hold it while the poll updates the rest.
    account: Arc<Account>,
    contract: Address,
    defend: bool,
    prover: Option<Prover>,
    deployment: Option<Deployment>,
    /// Its place in the game's challenges.
    cursor: Cursor,
    /// The postings it judged false, by what it knows of their challenge.
    challenged: BTreeMap<Posting, Known>,
    /// The postings whose challenge waits for their parent's, logged once.
    waiting: BTreeSet<Posting>,
    /// The postings whose challenge failed, alerted on until one lands.
    challenge_failed: BTreeSet<Posting>,
    /// The challenges whose defence a reorganisation took, to open again while it can still open: kept until it opens,
    /// as the cursor may have passed them.
    reopen: BTreeSet<u64>,
    games: Games,
    /// The copy it plays from: the follower's, or while following has stopped, as at an entry the replay refuses, the
    /// one last seen, from the start the copy's directory. It holds the verified prefix, so the games already held play
    /// on, and a posting the judge found false or a checkpoint to defend is still one the copy reaches.
    copy: PathBuf,
    /// The states its replays start from, which `follower` stores from the copy.
    states: Arc<States>,
    /// The follower of the copy, and the copy it follows. A poll that plays from another copy starts another, which
    /// goes on from the newest state stored.
    follower: Option<(PathBuf, Follower)>,
    /// When the follower's last pass over the copy ended.
    followed: Option<Instant>,
    /// Where the first follower of this process fetches the daily snapshot it starts from, until it has tried once.
    snapshots: Option<Snapshots>,
    /// Stops a follower's pass under way when the disputes drop, as when the watcher stops.
    stop: Stopper,
}

/// The games the watcher plays.
#[derive(Default)]
struct Games {
    /// The open challenges it is a side of, its own and those it defends in, by id, with the block its defence landed
    /// in while no read at or past that block has shown it.
    mine: BTreeMap<u64, Option<u64>>,
    /// The block each of its games' last moves landed in, by game.
    landed: BTreeMap<u64, u64>,
    /// The games whose move was refused or missed, alerted on.
    moves: MoveAlerts,
}

impl Games {
    /// Stops playing challenge `id`, resolving its games' alerts.
    fn forget(&mut self, id: u64) {
        self.mine.remove(&id);
        for game in id * SLOTS..(id + 1) * SLOTS {
            self.landed.remove(&game);
            if self.moves.forget(game) {
                info!(
                    alert_resolved = "watch_replay_move_failed",
                    challenge = id,
                    game,
                    "the replay challenge has ended"
                );
            }
        }
    }
}

impl Disputes {
    /// Proves with `prover` in place of the prover the config sets.
    #[cfg(test)]
    pub(crate) fn prove_with(&mut self, prover: Prover) {
        self.prover = Some(prover);
    }

    /// The watcher's disputes under `section`, on chain `chain_id`.
    /// Error cases:
    /// - the key file cannot be read or holds no key, or the stand-in prover's cannot
    /// - a production build is given the stand-in prover, or both provers are set
    pub(crate) fn open(section: &DisputeWatch, chain_id: u64, copy: PathBuf, instances: Gauge) -> anyhow::Result<Self> {
        let account = Arc::new(Account::load(&section.key_file, chain_id).context("dispute.key_file")?);
        anyhow::ensure!(
            cfg!(not(feature = "production")) || section.stand_in_prover_key_file.is_none(),
            "dispute.stand_in_prover_key_file is for development: a production build proves with the release's \
             prover, [dispute.prover]"
        );
        let env = ProverEnv { secrets: None, instances };
        let prover = Prover::configured(section.stand_in_prover_key_file.as_deref(), section.prover.as_ref(), env)
            .context("dispute's prover")?;
        Ok(Self {
            account,
            contract: section.contract,
            defend: section.defend,
            prover,
            deployment: None,
            cursor: Cursor::default(),
            challenged: BTreeMap::new(),
            waiting: BTreeSet::new(),
            challenge_failed: BTreeSet::new(),
            reopen: BTreeSet::new(),
            games: Games::default(),
            copy,
            states: Arc::default(),
            follower: None,
            followed: None,
            snapshots: None,
            stop: Stopper(Arc::default()),
        })
    }

    /// Returns these disputes, their first follower starting from the newest daily snapshot that `snapshots` fetches
    /// and the vault vouches for (`snapshot`).
    pub(crate) fn with_snapshots(self, snapshots: Snapshots) -> Self {
        Self { snapshots: Some(snapshots), ..self }
    }

    /// Returns the disputes of the watcher that `cfg` describes, under its `section`, as `open` returns them. Their
    /// first follower starts from a daily snapshot that `[follow]`'s origins publish (`Snapshots::for_watch`).
    /// Error cases:
    /// - as `open`, or as `Snapshots::for_watch`
    pub(crate) fn for_watch(
        section: &DisputeWatch,
        cfg: &crate::watch::WatchConfig,
        copy: PathBuf,
        instances: Gauge,
    ) -> anyhow::Result<Self> {
        Ok(Self::open(section, cfg.custody.chain_id, copy, instances)?.with_snapshots(Snapshots::for_watch(cfg)?))
    }

    /// Returns the states its replays start from, for a test.
    #[cfg(test)]
    pub(crate) fn states(&self) -> Arc<States> {
        self.states.clone()
    }

    /// Brings the states up to the copy at `copy` by one pass of its follower, on a blocking thread. The first pass
    /// replays the copy from the state of a daily snapshot that the vault vouches for (`start_from_snapshot`). The
    /// vault is read through `reader` at the final block `finalized`. Without such a state, the first pass replays the
    /// copy from the newest state stored for another copy, or from the copy's first command. A pass that fails is
    /// logged, and the poll plays from the states stored.
    /// Error cases:
    /// - the follower's thread panicked, which no later pass mends: the watcher stops
    async fn follow(
        &mut self,
        copy: &Path,
        (reader, finalized): (&WatchReader, Option<BlockRef>),
    ) -> anyhow::Result<()> {
        let same = self.follower.as_ref().is_some_and(|(followed, _)| followed == copy);
        if same && self.followed.is_some_and(|at| at.elapsed() < crate::dispute::states::FOLLOW_EVERY) {
            return Ok(());
        }
        let follower = match self.follower.take() {
            Some((followed, follower)) if followed == copy => follower,
            _ => {
                if !self.start_from_snapshot(reader, finalized, copy).await {
                    return Ok(());
                }
                Follower::new(LogClaims::new(copy).with_states(self.states.clone()), self.states.clone())
                    .stopping_with(self.stop.0.clone())
            }
        };
        let passed = tokio::task::spawn_blocking(move || {
            let mut follower = follower;
            let passed = follower.pass();
            (follower, passed)
        })
        .await;
        // Counted from the pass's end, so a poll right after a long pass follows nothing more.
        self.followed = Some(Instant::now());
        match passed {
            Ok((mut follower, passed)) => {
                let stalled = follower.failed_enough(&passed);
                match passed {
                    Err(e) if stalled => {
                        warn!(
                            alert = "replay_states_stalled",
                            "the replay dispute's states cannot follow the copy: {e:#}"
                        )
                    }
                    Err(e) => debug!("a pass of the replay dispute's states failed: {e:#}"),
                    Ok(applied) => debug!(applied, "the replay dispute's states follow the copy"),
                }
                self.follower = Some((copy.to_owned(), follower));
                Ok(())
            }
            Err(e) => Err(anyhow::anyhow!("the replay dispute's state follower panicked: {e}")),
        }
    }

    /// Pins the state of the newest daily snapshot that the vault vouches for, for the follower of `copy` to start
    /// from (`Snapshots::start`). The vault is read through `reader` at the final block `finalized`. The start runs once
    /// in each process, at the first follower's start, and not at all without snapshots.
    ///
    /// Returns whether the follower may start. It may not while the start waits for its reads
    /// (`snapshot::Start::Later`), as while the custody quorum admits no provider. A follower started then would
    /// replay the whole copy, so the next poll tries again.
    async fn start_from_snapshot(&mut self, reader: &WatchReader, finalized: Option<BlockRef>, copy: &Path) -> bool {
        let Some(snapshots) = self.snapshots.as_mut() else { return true };
        let outcome = match reader.admit().await {
            Err(e) => snapshots.unread(e.context("the disputes' custody quorum admits no provider")),
            Ok(()) => {
                let vault = AccountId(reader.vault().into_array());
                let domain = CheckpointDomain { chain_id: reader.chain_id(), vault };
                let vault = finalized.map(|at| snapshot::AtBlock { reader, at });
                snapshots.start(vault.as_ref(), (copy, domain), &self.states).await
            }
        };
        if outcome == snapshot::Start::Later {
            return false;
        }
        self.snapshots = None;
        true
    }

    /// The copy a poll plays from, given `copy`, the follower's while it follows: that one, else the last one seen.
    pub(super) fn copy_for(&mut self, copy: Option<PathBuf>) -> PathBuf {
        if let Some(copy) = copy {
            self.copy = copy;
        }
        self.copy.clone()
    }

    /// One poll at the agreed block `at`, `time` its time and `finalized` the final block then: challenges each posting
    /// in `differs` once, defends with `defend`, plays every game it is a side of from the copy at `copy`, the follower's,
    /// or with none the last one seen, and settles each challenge whose games ended. It first brings the states up to the
    /// copy, as `follow` does. A failure is logged and the next poll tries again. The dev scenario's watcher steps so;
    /// the watcher's own task follows, then plays (`task.rs`).
    /// Error cases:
    /// - as `follow`
    #[cfg(test)]
    pub(crate) async fn step(
        &mut self,
        reader: &WatchReader,
        observed: (BlockRef, u64, Option<BlockRef>),
        differs: &[(u64, B256)],
        copy: Option<PathBuf>,
    ) -> anyhow::Result<()> {
        let followed = self.copy_for(copy.clone());
        self.follow(&followed, (reader, observed.2)).await?;
        self.play(reader, observed, differs, copy).await;
        Ok(())
    }

    /// `step` with the states left as they stand, for a poll taken once they followed the copy.
    pub(super) async fn play(
        &mut self,
        reader: &WatchReader,
        observed: (BlockRef, u64, Option<BlockRef>),
        differs: &[(u64, B256)],
        copy: Option<PathBuf>,
    ) {
        if let Err(e) = self.poll(reader, observed, differs, copy).await {
            warn!("replay dispute poll failed: {e:#}");
        }
    }

    async fn poll(
        &mut self,
        reader: &WatchReader,
        (at, time, finalized): (BlockRef, u64, Option<BlockRef>),
        differs: &[(u64, B256)],
        copy: Option<PathBuf>,
    ) -> anyhow::Result<()> {
        // A claim computed with no state stored would replay the copy from its first command.
        if self.follower.is_none() {
            debug!("the replay dispute's states have not started following the copy, so the poll plays nothing");
            return Ok(());
        }
        let copy = self.copy_for(copy);
        let claims = LogClaims::new(&copy).with_states(self.states.clone());
        let reads = Pinned { reader, at, time };
        let account = Arc::clone(&self.account);
        let sends = Signed { reader, account: &account, at, sent: Default::default() };
        let deployment = match self.deployment {
            Some(deployment) => deployment,
            None => {
                let deployment = self.terms(&reads, reader).await?;
                *self.deployment.insert(deployment)
            }
        };
        // Its own challenges are read back first, so a restart challenges no posting it challenged before. A posting
        // counts challenged once the challenge lands, and again only once a read past it shows none.
        let final_count = match finalized {
            Some(block) => reads::count_at(reader, block, self.contract).await.unwrap_or(0),
            None => 0,
        };
        if self.read_new(&reads, &sends, &claims, final_count).await? {
            // One posting's failure is its own: the poll considers the others and plays on.
            for &(seq, root) in differs {
                if let Err(e) = self.consider(&reads, &sends, &claims, (seq, root)).await {
                    warn!(seq, "the posting is considered again at the next poll: {e:#}");
                }
            }
            self.end_failures_not_in(differs);
        }
        let side = Side { deployment, claims: &claims, prover: self.prover.as_ref(), publishes: true };
        let mut taken = Vec::new();
        for id in self.games.mine.keys().copied().collect::<Vec<_>>() {
            let challenge = reads.view(self.contract, challengeOfCall { id: U256::from(id) }).await?;
            let ours = challenge.challenger == self.account.address;
            let mut defends_any = false;
            for slot in 0..SLOTS {
                let game = id * SLOTS + slot;
                let state = reads.view(self.contract, gameAtCall { game: U256::from(game) }).await?;
                let defends = state.head.defender == self.account.address;
                defends_any |= defends;
                if state.head.defender.is_zero() || !(ours || defends) {
                    continue;
                }
                let played = side.play_after(&reads, &sends, game, &mut self.games.landed).await;
                record_move(&mut self.games.moves, (id, game), (time, deployment.move_time / 4), played);
            }
            // A game of the watcher's that ended against it is reported above. Its challenge is let go once a final
            // block holds its end, as a reorganisation can still undo the end at the latest.
            if challenge.status != OPEN {
                if reads::ended_at(reader, finalized, (self.contract, id)).await {
                    self.games.forget(id);
                }
                continue;
            }
            // A defence a read at or past its landing block does not show, which a reorganisation took, final challenge
            // or not, is opened again while it can still open.
            let shown = self.games.mine.get(&id).copied().flatten().is_none_or(|landed| at.number >= landed);
            if !ours && !defends_any && shown {
                warn!(challenge = id, "a reorganisation took the watcher's defence");
                taken.push(id);
                continue;
            }
            if let Err(e) = side.settle(&reads, &sends, id).await {
                warn!(challenge = id, "settling the challenge failed, and is tried again at the next poll: {e:#}");
            }
        }
        for id in taken {
            self.games.forget(id);
            self.reopen.insert(id);
        }
        for id in self.reopen.clone() {
            let challenge = reads.view(self.contract, challengeOfCall { id: U256::from(id) }).await?;
            let in_time = reads::defends_in_time(time, (challenge.openedAt, deployment.move_time));
            let attempt = match self.defend && challenge.status == OPEN && in_time {
                true => Some(self.defend_in(&reads, &sends, &claims, (id, &challenge)).await),
                false => None,
            };
            if let Some(Err(e)) = &attempt {
                warn!(challenge = id, "the defence was not opened again, and is tried at the next poll: {e:#}");
            }
            if !reads::keeps_reopening(attempt.as_ref()) {
                self.reopen.remove(&id);
            }
        }
        Ok(())
    }

    /// The game's terms, read at `reads`.
    async fn terms(&self, reads: &Pinned<'_>, reader: &WatchReader) -> anyhow::Result<Deployment> {
        use crate::dispute::contract::{availabilityCall, moveTimeCall, proofWindowCall, proofsCall, sessionTimeCall};
        Ok(Deployment {
            chain_id: reader.chain_id(),
            vault: reader.vault(),
            game: self.contract,
            proofs: reads.view(self.contract, proofsCall {}).await?,
            availability: reads.view(self.contract, availabilityCall {}).await?,
            move_time: reads.view(self.contract, moveTimeCall {}).await?,
            proof_window: reads.view(self.contract, proofWindowCall {}).await?,
            session_time: reads.view(self.contract, sessionTimeCall {}).await?,
        })
    }
}

/// Records in `moves` how a poll's play of `game`, of challenge `id`, went: a move the chain refused at two reads in a
/// row, or one that came due unmade, under Critical `watch_replay_move_failed`, resolved by the next move sent; an error
/// is logged.
fn record_move(
    moves: &mut MoveAlerts,
    (id, game): (u64, u64),
    (now, patience): (u64, u64),
    played: anyhow::Result<Played>,
) {
    let played = match played {
        Ok(played) => played,
        Err(e) => {
            error!(challenge = id, game, "replay dispute move failed: {e:#}");
            let why = format!("its move could not be made: {e:#}");
            if let Alert::Raise(why) = moves.failed(game, now, patience, why) {
                error!(
                    alert = "watch_replay_move_failed",
                    challenge = id,
                    game,
                    "a replay dispute game of the watcher's failed: {why}"
                );
            }
            return;
        }
    };
    if let Played::Moved(what, _) = &played {
        info!(challenge = id, game, what, "replay dispute move sent");
    }
    match moves.record(game, &played) {
        Alert::Raise(why) => error!(
            alert = "watch_replay_move_failed",
            challenge = id,
            game,
            "a replay dispute game of the watcher's failed: {why}"
        ),
        Alert::Resolve => {
            info!(alert_resolved = "watch_replay_move_failed", challenge = id, game, "the game moved again")
        }
        Alert::Lost => error!(
            alert = "watch_replay_game_lost",
            challenge = id,
            game,
            "a replay dispute game of the watcher's ended against it: a defence's bond is lost; a challenger loses its bond when a defence wins, and the inconclusive share when its game ends with both claims false"
        ),
        Alert::Quiet => {}
    }
}
