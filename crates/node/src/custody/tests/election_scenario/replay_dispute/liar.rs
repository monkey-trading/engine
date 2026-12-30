//! The scenario's dishonest side of a replay dispute. It plays the game as an honest side does but for its claims, which
//! are its log's up to a point and false after it, so the game dissects to the command, and inside it to the micro-step,
//! where they part. As a defender it defends a checkpoint posted with a false root; as a challenger it challenges an
//! honest one and may ask for the disputed command's publication though the defender's I is the log's. It may pad its
//! list with an address the step does not read.

use alloy::primitives::{Address, B256, U256, keccak256};
use alloy::sol_types::SolCall;
use anyhow::Context;
use engine_core::types::AccountId;
use engine_core::witness::Listed;

use crate::dispute::chain::{Endpoint, Reads, Sends, bond_of, posted_claims, refused};
use crate::dispute::claims::LogClaims;
use crate::dispute::contract::{
    GameClaim, GameState, OPEN, Opening, SLOTS, answerCall, challengeOfCall, gameAtCall, horizonLevelsCall, kind,
    listCall, openCall, pointsCall, postCall, requestCall, resumeCall, stage,
};
use crate::dispute::play::{Deployment, Played, Side, top_points};

/// The address a padded list adds: one no account holds.
const PADDING: AccountId = AccountId([0x99; 20]);

/// The dishonest side: where it sends from, the game, its log, and where its claims leave the log's.
pub(super) struct Liar {
    pub sends: Endpoint,
    pub deployment: Deployment,
    pub claims: LogClaims,
    /// The last position, and inside the disputed command the last micro-step, whose claim is the log's.
    pub honest: (u64, u64),
    /// Whether it asks once for the disputed command's publication.
    pub contest: bool,
    /// Whether it pads its list.
    pub pad: bool,
    /// Whether its claims past the log's fork the command prefix too, onto commands it could publish.
    pub fork: bool,
}

impl Liar {
    /// The liar's account.
    pub(super) fn address(&self) -> Address {
        self.sends.sender()
    }

    /// Makes the move due from the liar in `game`, if any, at the block `reads` pins.
    /// Error cases:
    /// - a read fails, its log cannot give a claim, or a move is refused but for having been made
    pub(super) async fn play(&self, reads: &impl Reads, game: u64) -> anyhow::Result<Played> {
        let contract = self.deployment.game;
        let state = GameState::from(reads.view(contract, gameAtCall { game: U256::from(game) }).await?);
        let challenge = reads.view(contract, challengeOfCall { id: U256::from(game / SLOTS) }).await?;
        if challenge.status != OPEN || state.stage == stage::OVER || state.stage == 0 {
            return Ok(Played::Over);
        }
        let id = U256::from(game);
        if state.suspended {
            return self.attempt("resume", resumeCall { game: id }).await;
        }
        let me = self.address();
        let (defender, challenger) = (state.defender == me, challenge.challenger == me);
        let challengers_move = state.challengerToMove && state.stage != stage::OPENING;
        match state.stage {
            stage::COMMANDS | stage::STEPS if defender && !challengers_move => {
                let points = reads.view(contract, pointsCall { game: id }).await?;
                let claims = self.claims_at(&state, &points)?;
                self.attempt("post", postCall { game: id, claims }).await
            }
            stage::OPENING if defender => self.open(reads, game, &state).await,
            stage::COMMANDS | stage::STEPS if challenger && challengers_move => {
                if state.stage == stage::STEPS && self.contest && !state.requested {
                    let deposit = bond_of(reads, contract, kind::AVAILABILITY).await?;
                    return self.attempt("request", requestCall { game: id, maxDeposit: deposit }).await;
                }
                let points = reads.view(contract, pointsCall { game: id }).await?;
                let theirs = posted_claims(&self.sends, contract, game, reads.number(), state.tail.posted).await?;
                let mine = self.claims_at(&state, &points)?;
                let halt = match state.stage {
                    stage::STEPS => {
                        let (mut engine, _, disputed) = self.claims.before(state.commandSeq)?;
                        disputed.halt(&mut engine)?
                    }
                    _ => B256::ZERO,
                };
                self.attempt("answer", answerCall { game: id, theirs, mine, halt }).await
            }
            stage::LISTS if (defender && !state.defenderListed) || (challenger && !state.challengerListed) => {
                let side = Side { deployment: self.deployment, claims: &self.claims, prover: None, publishes: false };
                let mut entries = side.honest_list(&state).await?;
                if self.pad {
                    entries.push(Listed::Account(PADDING));
                }
                let entries = serde_json::to_vec(&entries).context("encoding the list")?;
                self.attempt("list", listCall { game: id, entries: entries.into() }).await
            }
            _ => Ok(Played::Waiting),
        }
    }

    /// The defender's opening of the disputed command: its I, stamp, seal and HALT's digest as the log holds them, and
    /// its claims at the first round's points.
    async fn open(&self, reads: &impl Reads, game: u64, state: &GameState) -> anyhow::Result<Played> {
        let seq = state.hi - 1;
        let (mut engine, _, disputed) = self.claims.before(seq)?;
        let halt = disputed.halt(&mut engine)?;
        let levels = reads.view(self.deployment.game, horizonLevelsCall {}).await?;
        let claims = self.step_claims(seq, &top_points(1u64 << (4 * u32::from(levels))))?;
        let input = disputed.input.commitment();
        let opening = Opening {
            inputRoot: input.root,
            inputLength: input.len,
            stamp: u64::try_from(disputed.entry.sequenced.ts).context("a stamp before 1970")?,
            seal: disputed.input.seal().map(<[u8]>::to_vec).unwrap_or_default().into(),
            halt,
        };
        self.attempt("open", openCall { game: U256::from(game), opening, claims }).await
    }

    /// The liar's claims at the round's `points`: between commands while the game dissects them, else inside the
    /// disputed command.
    fn claims_at(&self, state: &GameState, points: &[u64]) -> anyhow::Result<Vec<GameClaim>> {
        if state.stage == stage::COMMANDS {
            let honest = self.claims.command_claims(points)?;
            let lie = |(&position, claim): (&u64, crate::dispute::claims::CommandClaim)| match position <= self.honest.0
            {
                true => GameClaim::from(claim),
                false if self.fork => {
                    GameClaim { root: false_word(b"root", position), second: false_word(b"prefix", position) }
                }
                false => GameClaim { root: false_word(b"root", position), second: claim.prefix },
            };
            return Ok(points.iter().zip(honest).map(lie).collect());
        }
        self.step_claims(state.commandSeq, points)
    }

    /// The liar's claims after `steps` micro-steps of the command at `seq`.
    fn step_claims(&self, seq: u64, steps: &[u64]) -> anyhow::Result<Vec<GameClaim>> {
        let (mut engine, _, disputed) = self.claims.before(seq)?;
        let honest = disputed.claims(&mut engine, steps)?;
        let lie = |(&step, claim): (&u64, engine_core::machine::Claim)| match step <= self.honest.1 {
            true => GameClaim::from(claim),
            false => GameClaim { root: false_word(b"root", step), second: false_word(b"continuation", step) },
        };
        Ok(steps.iter().zip(honest).map(lie).collect())
    }

    /// Sends `call` to the game, reading a refusal as the move made.
    async fn attempt<C: SolCall + Send>(&self, what: &'static str, call: C) -> anyhow::Result<Played> {
        match self.sends.send(self.deployment.game, call.abi_encode(), crate::dispute::chain::WHENEVER).await {
            Ok(block) => Ok(Played::Moved(what, block)),
            Err(e) if refused(&e) => Ok(Played::Waiting),
            Err(e) => Err(e.context(format!("the liar's {what}"))),
        }
    }
}

/// A false word the liar claims at `at`.
pub(super) fn false_word(tag: &[u8], at: u64) -> B256 {
    keccak256([tag, &at.to_be_bytes()].concat())
}
