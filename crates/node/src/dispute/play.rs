//! One side's play of one replay dispute game: each poll reads the game at an agreed block and makes the move due
//! from this side, if any. The defender posts its claims, opens the disputed command with its I and HALT's digest,
//! and posts its list; the challenger answers each round with the defender's claims and its own, asks for the command's
//! publication when the defender's I is not the command its log holds, and posts its list. Either side calls a
//! timeout the other side missed, resumes a game whose publication is answered, and proves the last step when it holds
//! a prover. Every move is computed from the side's own log (`claims`). A move anyone may make (a timeout, a resumption,
//! a settlement) that the chain refuses was made by another transaction; one only this side may make that the chain
//! refuses, or that comes due unmade, is reported (`Played::Refused`, `Played::Missed`). A side reads a game again only
//! at or past the block its last move in it landed in (`play_after`), so it never makes a move twice from a read that
//! does not show the first.

use alloy::primitives::{Address, B256, Bytes, U256};
use anyhow::{Context, bail, ensure};
use engine_core::guest::Binding;
use engine_core::witness::Listed;
use tracing::{debug, info, warn};

use crate::checkpoints::store::checkpointAtCall;
use crate::dispute::chain::{Reads, Sends, WHENEVER, posted_claims, posted_list};
use crate::dispute::claims::LogClaims;
use crate::dispute::contract::{
    ChallengeState, GameClaim, GameState, OPEN, Opening, SLOTS, answerCall, challengeOfCall, closeCall, gameAtCall,
    horizonLevelsCall, listCall, openCall, outcome, pointsCall, postCall, resumeCall, settleCall, stage, timeoutCall,
};
use crate::dispute::prove::{Prover, Step};

/// The deployment a game is of: the chain, the vault and the game's contracts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Deployment {
    pub chain_id: u64,
    pub vault: Address,
    pub game: Address,
    pub proofs: Address,
    /// The availability contract the game asks for a command's publication.
    pub availability: Address,
    pub move_time: u64,
    pub proof_window: u64,
    pub session_time: u64,
}

/// What a poll of a game did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Played {
    /// A move was sent, named, and landed in the block given.
    Moved(&'static str, u64),
    /// Nothing is due from this side.
    Waiting,
    /// The chain refused this side's own move, named, for the reason given: the game is lost unless it is made yet.
    Refused(&'static str, String),
    /// This side's own move, named, came due unmade: anyone may now end the game against it.
    Missed(&'static str),
    /// The game ended against this side, whether or not its challenge has ended too: a defence's bond is lost; a
    /// challenger loses its whole bond when a defence wins, and the inconclusive share when its game ends with both
    /// claims false and no defence wins.
    Lost,
    /// This side's proof of the last step cannot finish within the game's proof window and session time, for the
    /// reason given. Unless the other side proves the step, the game ends inconclusive.
    Unproved(String),
    /// The game or its challenge has ended.
    Over,
}

/// One side of the games it plays: its log, its prover, if it proves, and whether it publishes the command it opens a
/// game with when the challenger asks for it, which the trading server leaves to its `[availability]` responder.
pub(crate) struct Side<'a> {
    pub deployment: Deployment,
    pub claims: &'a LogClaims,
    pub prover: Option<&'a Prover>,
    pub publishes: bool,
}

impl Side<'_> {
    /// Plays `game` as `play` does, unless this side's last move in it, which `landed` holds by game, landed in a block
    /// past the one `reads` pins, which then does not show it yet; records the block of a move it sends.
    /// Error cases:
    /// - as `play`
    pub(crate) async fn play_after(
        &self,
        reads: &impl Reads,
        sends: &impl Sends,
        game: u64,
        landed: &mut std::collections::BTreeMap<u64, u64>,
    ) -> anyhow::Result<Played> {
        if landed.get(&game).is_some_and(|&block| reads.number() < block) {
            return Ok(Played::Waiting);
        }
        let played = self.play(reads, sends, game).await?;
        match played {
            Played::Moved(_, block) => {
                landed.insert(game, block);
            }
            Played::Over => {
                landed.remove(&game);
            }
            _ => {}
        }
        Ok(played)
    }

    /// Makes the move due from this side in `game`, if any, at the block `reads` pins.
    /// Error cases:
    /// - a read fails, the side's log cannot give the move's claims, or the move is refused for any reason but that it
    ///   was already made
    pub(crate) async fn play(&self, reads: &impl Reads, sends: &impl Sends, game: u64) -> anyhow::Result<Played> {
        let contract = self.deployment.game;
        let state = GameState::from(reads.view(contract, gameAtCall { game: U256::from(game) }).await?);
        let challenge = reads.view(contract, challengeOfCall { id: U256::from(game / SLOTS) }).await?;
        let me = sends.sender();
        let (defender, challenger) = (state.defender == me, challenge.challenger == me);
        if challenge.status != OPEN || state.stage == stage::OVER || state.stage == 0 {
            // A game another caller ended against this side, a missed move's timeout among them, is reported, whether or
            // not its challenge has ended too.
            let lost = match state.outcome {
                outcome::CHALLENGER_WON => defender,
                outcome::DEFENDER_WON => challenger,
                outcome::BOTH_LOST => defender || challenger,
                _ => false,
            };
            return Ok(if lost { Played::Lost } else { Played::Over });
        }
        let now = reads.time();
        if state.suspended {
            if defender
                && self.publishes
                && let Some(published) = self.publish(reads, sends, game, &state).await?
            {
                return Ok(published);
            }
            // The game's clock restarted when the publication ended. A late resume eats into the next move's time, so
            // the resume is due now.
            return self.attempt((sends, now), "resume", resumeCall { game: U256::from(game) }).await;
        }
        let due = now >= state.due;
        match state.stage {
            stage::COMMANDS | stage::STEPS | stage::OPENING => {
                let challengers_move = state.challengerToMove && state.stage != stage::OPENING;
                if due {
                    // The side to move missed it; anyone ends the game.
                    if (challengers_move && !challenger) || (!challengers_move && !defender) {
                        return self
                            .attempt((sends, WHENEVER), "timeout", timeoutCall { game: U256::from(game) })
                            .await;
                    }
                    let what = match (challengers_move, state.stage) {
                        (true, _) => "answer",
                        (false, stage::OPENING) => "open",
                        (false, _) => "post",
                    };
                    return Ok(Played::Missed(what));
                }
                if defender && !challengers_move {
                    return self.defend(reads, sends, game, &state).await;
                }
                if challenger && challengers_move {
                    return self.answer(reads, sends, game, &state, &challenge).await;
                }
                Ok(Played::Waiting)
            }
            stage::LISTS if !due => self.list(sends, game, &state, defender, challenger).await,
            stage::LISTS | stage::PROVING => {
                let window_end = proof_window(&self.deployment, &state);
                let played = match (proving(&self.deployment, window_end, now), self.prover) {
                    (Proving::Timeout, _) => {
                        self.attempt((sends, WHENEVER), "timeout", timeoutCall { game: U256::from(game) }).await?
                    }
                    (Proving::Prove(window), Some(prover)) if defender || challenger => {
                        prover.prove(self, (reads, sends), game, (&state, &challenge), window).await?
                    }
                    _ => Played::Waiting,
                };
                // Proving goes on without a list this side missed, as though its side read nothing.
                let unlisted = state.stage == stage::LISTS
                    && ((defender && !state.defenderListed) || (challenger && !state.challengerListed));
                Ok(if unlisted && played == Played::Waiting { Played::Missed("list") } else { played })
            }
            other => {
                debug!(game, stage = other, "no move due");
                Ok(Played::Waiting)
            }
        }
    }

    /// Closes challenge `id` at once when the store no longer holds its checkpoint as it was challenged, another dispute
    /// having struck it, so its hold ends with no wait for its games; otherwise settles it once its defences' time has
    /// passed and no game of it plays. While one plays, it ends each game this side is no party to whose move is past
    /// due, and resumes each whose publication ended, as anyone may, so a game its party abandoned holds nothing.
    /// Error cases:
    /// - a read fails, or the close or settlement is refused for any reason but that another transaction made it
    pub(crate) async fn settle(&self, reads: &impl Reads, sends: &impl Sends, id: u64) -> anyhow::Result<Played> {
        let challenge = reads.view(self.deployment.game, challengeOfCall { id: U256::from(id) }).await?;
        if challenge.status != OPEN {
            return Ok(Played::Over);
        }
        let store = crate::checkpoints::store::address(engine_core::types::AccountId(self.deployment.vault.into()));
        let record = reads.view(store, checkpointAtCall { seq: challenge.seq }).await?;
        let standing = !record.signer.is_zero()
            && (record.epoch, record.postedAt, record.root) == (challenge.epoch, challenge.postedAt, challenge.root);
        if !standing {
            return self.attempt((sends, WHENEVER), "close", closeCall { id: U256::from(id) }).await;
        }
        if challenge.live != 0 {
            return self.keep(reads, sends, id, challenge.challenger).await;
        }
        if reads.time() < challenge.openedAt + self.deployment.move_time {
            return Ok(Played::Waiting);
        }
        self.attempt((sends, WHENEVER), "settle", settleCall { id: U256::from(id) }).await
    }

    /// Plays each game of challenge `id`, whose challenger is `challenger`, that this side is no party to, which can only
    /// end it once its move is past due or resume it once its publication ended: the first move made, or `Waiting`.
    /// Error cases:
    /// - as `play`
    async fn keep(
        &self,
        reads: &impl Reads,
        sends: &impl Sends,
        id: u64,
        challenger: Address,
    ) -> anyhow::Result<Played> {
        let me = sends.sender();
        if challenger == me {
            return Ok(Played::Waiting);
        }
        for game in id * SLOTS..(id + 1) * SLOTS {
            let state = GameState::from(reads.view(self.deployment.game, gameAtCall { game: U256::from(game) }).await?);
            if state.defender.is_zero() || state.defender == me || state.stage == stage::OVER {
                continue;
            }
            if let played @ Played::Moved(..) = self.play(reads, sends, game).await? {
                return Ok(played);
            }
        }
        Ok(Played::Waiting)
    }

    /// The defender's move: its claims at the round's points, or with one command left its opening.
    async fn defend(
        &self,
        reads: &impl Reads,
        sends: &impl Sends,
        game: u64,
        state: &GameState,
    ) -> anyhow::Result<Played> {
        let points = reads.view(self.deployment.game, pointsCall { game: U256::from(game) }).await?;
        let id = U256::from(game);
        if state.stage != stage::OPENING {
            let (claims, _) = self.round_claims(state, points, (state.tail.defenderClaim.clone(), false)).await?;
            return self.own(sends, state, "post", postCall { game: id, claims }).await;
        }
        let seq = state.hi - 1;
        let levels = reads.view(self.deployment.game, horizonLevelsCall {}).await?;
        let top = top_points(1u64 << (4 * u32::from(levels)));
        let agreed = state.tail.agreed.clone();
        let (opening, claims) = self
            .claims
            .blocking(move |log| {
                let (mut engine, prefix, disputed) = log.before(seq)?;
                // A copy that does not stand at the agreed claim proves the state it started from wrong.
                if let Err(e) = stands_at(&engine.state_root(), prefix, &agreed, seq) {
                    log.forget_command(seq);
                    return Err(e);
                }
                let _replaying = log.replaying();
                let mut copy = LogClaims::copy(&engine)?;
                let halt = disputed.halt(&mut engine)?;
                let claims: Vec<GameClaim> =
                    disputed.claims(&mut copy, &top)?.into_iter().map(GameClaim::from).collect();
                let input = disputed.input.commitment();
                let opening = Opening {
                    inputRoot: input.root,
                    inputLength: input.len,
                    stamp: u64::try_from(disputed.entry.sequenced.ts).context("a stamp before 1970")?,
                    seal: disputed.input.seal().map(<[u8]>::to_vec).unwrap_or_default().into(),
                    halt,
                };
                Ok((opening, claims))
            })
            .await?;
        info!(game, seq, "opening the disputed command");
        self.own(sends, state, "open", openCall { game: id, opening, claims }).await
    }

    /// The challenger's answer: the defender's claims, read from their log, with its own at the same points. Inside a
    /// command whose I is not the one its log holds, it asks for the command's publication instead, once. A stamp that
    /// is not the command's is the defender's own: the game's INIT names it, a proof from there shows the command
    /// malformed, and the challenger plays on from its log.
    async fn answer(
        &self,
        reads: &impl Reads,
        sends: &impl Sends,
        game: u64,
        state: &GameState,
        challenge: &ChallengeState,
    ) -> anyhow::Result<Played> {
        let points = reads.view(self.deployment.game, pointsCall { game: U256::from(game) }).await?;
        let theirs = posted_claims(sends, self.deployment.game, game, reads.number(), state.tail.posted).await?;
        ensure!(theirs.len() == points.len(), "the posted claims are not the round's points");
        let mut halt = B256::ZERO;
        if state.stage != stage::COMMANDS {
            let (seq, before) = (state.commandSeq, state.tail.prefixBefore);
            let (own, digest) = self
                .claims
                .blocking(move |log| {
                    let (mut engine, prefix, disputed) = log.before(seq)?;
                    if prefix != before {
                        log.forget_command(seq);
                        bail!("this side's log does not reach the prefix agreed before seq {seq}");
                    }
                    Ok((disputed.input.commitment(), disputed.halt(&mut engine)?))
                })
                .await?;
            if !names_input(own, state) {
                if state.requested {
                    bail!("the defender's I for seq {seq} is not the command this side's log holds");
                }
                warn!(
                    game,
                    seq,
                    challenge = challenge.seq,
                    "the defender's I is not this log's command: asking for it"
                );
                return self.request(reads, sends, game, state).await;
            }
            halt = digest;
        }
        let (mine, logged) = self.round_claims(state, points, (state.tail.challengerClaim.clone(), true)).await?;
        let mine = if state.stage == stage::COMMANDS { answer_claims((mine, &logged), &theirs) } else { mine };
        let call = answerCall { game: U256::from(game), theirs, mine, halt };
        self.own(sends, state, "answer", call).await
    }

    /// This side's list of the last step, once.
    async fn list(
        &self,
        sends: &impl Sends,
        game: u64,
        state: &GameState,
        defender: bool,
        challenger: bool,
    ) -> anyhow::Result<Played> {
        let listed = (defender && state.defenderListed) || (challenger && state.challengerListed);
        if listed || !(defender || challenger) {
            return Ok(Played::Waiting);
        }
        let entries = self.honest_list(state).await?;
        let entries = serde_json::to_vec(&entries).context("encoding the list")?;
        self.own(sends, state, "list", listCall { game: U256::from(game), entries: entries.into() }).await
    }

    /// The list an honest side posts for `state`'s last step.
    /// Error cases:
    /// - the log cannot replay to the command, or the step's witness cannot be built
    pub(crate) async fn honest_list(&self, state: &GameState) -> anyhow::Result<Vec<Listed>> {
        let (seq, step) = (state.commandSeq, state.lo);
        self.claims
            .blocking(move |log| {
                let (mut lead, _, disputed) = log.before(seq)?;
                let mut whole = LogClaims::copy(&lead)?;
                let unit = disputed.unit(&mut lead, &mut whole, step)?;
                unit.honest_list(&whole, &disputed)
            })
            .await
    }

    /// Returns the guest's input for `state`'s last step and the statement that a proof of it makes, from the lists the
    /// sides posted. The statement is the guest's own output, run natively on the input, so a proof of the input states
    /// it. The first step from a game's INIT, the command's first continuation, makes the malformed statement when INIT
    /// names another timestamp than the command's.
    /// Error cases:
    /// - a list cannot be read, or as `honest_list`
    /// - the guest rejects the input, as for posted lists whose witness the step rejects
    pub(crate) async fn step(
        &self,
        reads: &impl Reads,
        sends: &impl Sends,
        game: u64,
        state: &GameState,
        challenge: &ChallengeState,
    ) -> anyhow::Result<Step> {
        let posted = async |listed: bool, side: Address, hash: B256| -> anyhow::Result<Bytes> {
            if !listed {
                return Ok(Bytes::new());
            }
            posted_list(sends, self.deployment.game, (game, side), reads.number(), hash).await
        };
        let first = posted(state.defenderListed, state.defender, state.tail.defenderList).await?.to_vec();
        let second = posted(state.challengerListed, challenge.challenger, state.tail.challengerList).await?.to_vec();
        let (seq, step, stamp) = (state.commandSeq, state.lo, state.stamp);
        let Deployment { chain_id, vault, game: contract, .. } = self.deployment;
        let binding = Binding { chain_id, vault, game: contract, release: challenge.release, step };
        self.claims
            .blocking(move |log| {
                let (mut lead, _, disputed) = log.before(seq)?;
                let mut whole = LogClaims::copy(&lead)?;
                let input = if step == 0 && u64::try_from(disputed.entry.sequenced.ts).ok() != Some(stamp) {
                    disputed.malformed_input(&mut whole, (binding, stamp), [first, second])?
                } else {
                    let unit = disputed.unit(&mut lead, &mut whole, step)?;
                    unit.input(&whole, &disputed, binding, [first, second])?
                };
                // The guest's own run states what a proof of the input states.
                let statement = engine_core::guest::run(&input).context("the guest rejects the step's input")?.encode();
                Ok(Step { input, statement })
            })
            .await
    }

    /// This side's claims at the round's `points`, between commands or inside the disputed command, after checking that
    /// its copy stands at the claim the game agrees at the round's start and, between commands, reaches `own`, its own
    /// claim at the round's end: a copy the host changed claims nothing. The challenger (`challenger`) also stands at an
    /// agreed claim whose prefix is not its log's, one it took from the defender (`answer_claims`). Between commands,
    /// with each point's prefix over the events the copy's entries carry, beside the claims' prefix over the events its
    /// replay computes.
    /// Error cases:
    /// - the copy cannot replay to the points, or stands elsewhere at either end
    async fn round_claims(
        &self,
        state: &GameState,
        points: Vec<u64>,
        (own, challenger): (GameClaim, bool),
    ) -> anyhow::Result<(Vec<GameClaim>, Vec<B256>)> {
        let (lo, hi, agreed) = (state.lo, state.hi, state.tail.agreed.clone());
        if state.stage == stage::COMMANDS {
            return self
                .claims
                .blocking(move |log| {
                    let positions: Vec<u64> = std::iter::once(lo).chain(points).chain(std::iter::once(hi)).collect();
                    let mut read = log.command_claims(&positions)?;
                    let (start, end) = (read.remove(0), read.pop().expect("the round's end"));
                    let (start, end) = (GameClaim::from(start), GameClaim::from(end));
                    let forked = challenger && start.second != agreed.second;
                    // A check that fails proves the claims or the state they started from wrong, so the next round
                    // computes them again from the log. A start at the agreed claim proves its state, which stays.
                    if start != agreed && !forked {
                        log.forget_round(&positions);
                        bail!("this side's copy does not stand at the claim agreed after {lo} commands");
                    }
                    if end != own {
                        log.forget_past_start(&positions, start == agreed);
                        bail!("this side's copy does not reach its own claim after {hi} commands");
                    }
                    let logged = read.iter().map(|claim| claim.logged).collect();
                    Ok((read.into_iter().map(GameClaim::from).collect(), logged))
                })
                .await;
        }
        let seq = state.commandSeq;
        self.claims
            .blocking(move |log| {
                let (mut engine, _, disputed) = log.before(seq)?;
                let steps: Vec<u64> = std::iter::once(lo).chain(points).collect();
                // The place is given up before `forget_command` below takes the command's lock, which a replay to the
                // command holds while it waits for a place.
                let mut claims: Vec<GameClaim> = {
                    let _replaying = log.replaying();
                    disputed.claims(&mut engine, &steps)?.into_iter().map(GameClaim::from).collect()
                };
                let start = claims.remove(0);
                // Inside the command the game's INIT may name another stamp, so the agreed root is what is checked.
                if start.root != agreed.root {
                    log.forget_command(seq);
                    bail!("this side's copy does not stand at the root agreed at step {lo}");
                }
                Ok((claims, Vec::new()))
            })
            .await
    }
}

mod moves;
mod rules;

use rules::stands_at;
pub(crate) use rules::{Proving, Window, answer_claims, names_input, proof_window, proving, read_list, top_points};

#[cfg(test)]
mod tests;
