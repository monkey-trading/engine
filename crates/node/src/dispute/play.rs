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

use alloy::primitives::{Address, B256, Bytes, U256, keccak256};
use alloy::sol_types::SolCall;
use anyhow::{Context, bail, ensure};
use engine_core::machine::Claim;
use engine_core::witness::Listed;
use tracing::{debug, info, warn};

use crate::checkpoints::store::checkpointAtCall;
use crate::dispute::chain::{Due, Reads, Sends, WHENEVER, posted_claims, posted_list, refused};
use crate::dispute::claims::LogClaims;
use crate::dispute::contract::{
    ChallengeState, GameClaim, GameState, OPEN, Opening, SLOTS, Statement, answerCall, challengeOfCall, closeCall,
    gameAtCall, horizonLevelsCall, listCall, openCall, outcome, pointsCall, postCall, requestCall, resumeCall,
    settleCall, stage, timeoutCall,
};
use crate::dispute::prove::Prover;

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
            return self.attempt(sends, "resume", resumeCall { game: U256::from(game) }).await;
        }
        let due = now >= state.due;
        match state.stage {
            stage::COMMANDS | stage::STEPS | stage::OPENING => {
                let challengers_move = state.challengerToMove && state.stage != stage::OPENING;
                if due {
                    // The side to move missed it; anyone ends the game.
                    if (challengers_move && !challenger) || (!challengers_move && !defender) {
                        return self.attempt(sends, "timeout", timeoutCall { game: U256::from(game) }).await;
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
                let proving_from = if state.stage == stage::LISTS { state.due } else { state.provingFrom };
                let played = match (proving(&self.deployment, proving_from, now), self.prover) {
                    (Proving::Timeout, _) => {
                        self.attempt(sends, "timeout", timeoutCall { game: U256::from(game) }).await?
                    }
                    (Proving::Prove { opens }, Some(prover)) if defender || challenger => {
                        prover.prove(self, (reads, sends), game, (&state, &challenge), opens).await?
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
            return self.attempt(sends, "close", closeCall { id: U256::from(id) }).await;
        }
        if challenge.live != 0 {
            return self.keep(reads, sends, id, challenge.challenger).await;
        }
        if reads.time() < challenge.openedAt + self.deployment.move_time {
            return Ok(Played::Waiting);
        }
        self.attempt(sends, "settle", settleCall { id: U256::from(id) }).await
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
            return self.own((sends, state.due), "post", postCall { game: id, claims }).await;
        }
        let seq = state.hi - 1;
        let levels = reads.view(self.deployment.game, horizonLevelsCall {}).await?;
        let top = top_points(1u64 << (4 * u32::from(levels)));
        let agreed = state.tail.agreed.clone();
        let (opening, claims) = self
            .claims
            .blocking(move |log| {
                let (mut engine, prefix, disputed) = log.before(seq)?;
                stands_at(&engine.state_root(), prefix, &agreed, seq)?;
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
        self.own((sends, state.due), "open", openCall { game: id, opening, claims }).await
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
                    ensure!(prefix == before, "this side's log does not reach the prefix agreed before seq {seq}");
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
                return self.own((sends, state.due), "request", requestCall { game: U256::from(game) }).await;
            }
            halt = digest;
        }
        let (mine, logged) = self.round_claims(state, points, (state.tail.challengerClaim.clone(), true)).await?;
        let mine = if state.stage == stage::COMMANDS { answer_claims((mine, &logged), &theirs) } else { mine };
        let call = answerCall { game: U256::from(game), theirs, mine, halt };
        self.own((sends, state.due), "answer", call).await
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
        self.own((sends, state.due), "list", listCall { game: U256::from(game), entries: entries.into() }).await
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

    /// The statement a proof of `state`'s last step makes, from the lists the sides posted. A step from the game's INIT
    /// whose stamp is not the command's makes the malformed statement, as the guest's does.
    /// Error cases:
    /// - a list cannot be read, or as `honest_list`
    pub(crate) async fn statement(
        &self,
        reads: &impl Reads,
        sends: &impl Sends,
        game: u64,
        state: &GameState,
        challenge: &ChallengeState,
    ) -> anyhow::Result<Vec<u8>> {
        let posted = async |listed: bool, side: Address, hash: B256| -> anyhow::Result<Bytes> {
            if !listed {
                return Ok(Bytes::new());
            }
            posted_list(sends, self.deployment.game, (game, side), reads.number(), hash).await
        };
        let first = posted(state.defenderListed, state.defender, state.tail.defenderList).await?;
        let second = posted(state.challengerListed, challenge.challenger, state.tail.challengerList).await?;
        let lists = [keccak256(&first), keccak256(&second)];
        let (seq, step, stamp) = (state.commandSeq, state.lo, state.stamp);
        let agreed = Claim { root: state.tail.agreed.root, continuation: state.tail.agreed.second };
        let (input, pre, post, weights, halt, malformed) = self
            .claims
            .blocking(move |log| {
                let decode = |bytes: &Bytes| read_list(bytes);
                let (mut lead, _, disputed) = log.before(seq)?;
                let input = disputed.input.commitment();
                if step == 0 && u64::try_from(disputed.entry.sequenced.ts).ok() != Some(stamp) {
                    let zero = Claim { root: B256::ZERO, continuation: B256::ZERO };
                    return Ok((input, agreed, zero, [0, 0], None, true));
                }
                let mut whole = LogClaims::copy(&lead)?;
                let unit = disputed.unit(&mut lead, &mut whole, step)?;
                let (pre, post, weights, halt) =
                    unit.outcome(&mut whole, &disputed, [decode(&first), decode(&second)])?;
                Ok((input, pre, post, weights, halt, false))
            })
            .await?;
        let statement = Statement {
            chain_id: self.deployment.chain_id,
            vault: self.deployment.vault,
            game: self.deployment.game,
            release: challenge.release,
            step,
            input,
            pre,
            post,
            lists,
            weights,
            halt,
            malformed,
        };
        Ok(statement.encode())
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
                    ensure!(
                        start == agreed || forked,
                        "this side's copy does not stand at the claim agreed after {lo} commands"
                    );
                    ensure!(end == own, "this side's copy does not reach its own claim after {hi} commands");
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
                let mut claims: Vec<GameClaim> =
                    disputed.claims(&mut engine, &steps)?.into_iter().map(GameClaim::from).collect();
                let start = claims.remove(0);
                // Inside the command the game's INIT may name another stamp, so the agreed root is what is checked.
                ensure!(start.root == agreed.root, "this side's copy does not stand at the root agreed at step {lo}");
                Ok((claims, Vec::new()))
            })
            .await
    }

    /// Sends `call`, a move anyone may make at any time, to the game, reading a refusal as the move already made by
    /// another transaction.
    async fn attempt<C: SolCall + Send>(
        &self,
        sends: &impl Sends,
        what: &'static str,
        call: C,
    ) -> anyhow::Result<Played> {
        match sends.send(self.deployment.game, call.abi_encode(), WHENEVER).await {
            Ok(block) => Ok(Played::Moved(what, block)),
            Err(e) if refused(&e) => {
                debug!(what, "the move was refused: {e:#}");
                Ok(Played::Waiting)
            }
            Err(e) => Err(e.context(format!("sending {what}"))),
        }
    }

    /// Sends `call`, a move only this side may make, by `due`, the game's deadline for it. No other transaction makes
    /// it, and the side reads the game only at or past the block of its last move (`play_after`), so a refusal is the
    /// move's own: reported, never read as made.
    async fn own<C: SolCall + Send>(
        &self,
        (sends, due): (&impl Sends, Due),
        what: &'static str,
        call: C,
    ) -> anyhow::Result<Played> {
        match sends.send(self.deployment.game, call.abi_encode(), due).await {
            Ok(block) => Ok(Played::Moved(what, block)),
            Err(e) if refused(&e) => Ok(Played::Refused(what, format!("{e:#}"))),
            Err(e) => Err(e.context(format!("sending {what}"))),
        }
    }
}

mod rules;

use rules::stands_at;
pub(crate) use rules::{Proving, answer_claims, names_input, proving, read_list, top_points};

#[cfg(test)]
mod tests;
