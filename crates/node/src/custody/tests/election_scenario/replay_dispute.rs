//! The replay dispute dev scenario, which `scripts/dev-replay-dispute.sh` runs. On Anvil the vault's timelock names the
//! replay dispute game beside its availability contracts, with the stand-in verifier and program record, a day's
//! challenge window, an hour a move and eight rounds inside a command; a dev node posts its checkpoints, starts MONKEY
//! emissions and has a trader lose a round trip. It checks:
//! 1. a liar challenges an honest checkpoint and the node defends it through its reserved defence, which plays on once
//!    the run that opened it ends, as at a turn's handover, to the last micro-step, where no one proves it by the
//!    deadlines: the game is inconclusive, the checkpoint stands, a fifth of the challenger's bond is the vault's house
//!    capital, and the reserved defence, which posted no bond, forfeits nothing;
//! 2. A liar challenges a later honest checkpoint. The member that opens its reserved defence stops. Once the defence's
//!    move has waited half a move's time, the member that holds the key next takes it over to its own relayer. The liar
//!    asks for the last command's publication. The node's responder publishes it through Availability's command entry
//!    point while the game's clocks wait, and the game resumes with the time it had left. The node proves the last
//!    micro-step with the stand-in prover. Its defence, which posted no bond, takes the challenger's less the vault's
//!    fifth, and the publisher's gas is paid from the liar's deposit;
//! 3. the node's relayer runs dry while it sequences more than 16^4 commands and closes the MONKEY period, and a checkpoint
//!    signed with its key over the log's prefix with a false root at the close is posted: the watcher challenges it and
//!    a liar defends it, the commands dissect in five rounds and the close's micro-steps in eight, the liar pads its
//!    list, two verification sessions open, the first decides, and the checkpoint is struck with its signer, the
//!    watcher's bond returned and the liar's paid to it.
//!
//! The module `cap` holds the node's checkpoints to a small interval cap through posting outages. The module
//! `snapshot` starts the watcher's disputes from a daily snapshot that the vault vouches for. The module `proved`
//! strikes a false root with a real proof of the release's guest, on a machine that can prove.

mod cap;
mod liar;
mod players;
mod proved;
mod snapshot;
mod take_over;

use std::sync::Arc;
use std::time::Duration;

use alloy::primitives::{Address, B256, U256};
use alloy::sol;
use alloy::sol_types::SolCall;
use axum::http::StatusCode;
use engine_core::Fixed;
use engine_core::command::{AdminCommand, Command};
use engine_core::event::Event;
use engine_core::types::{AccountId, Side as TradeSide};
use k256::ecdsa::SigningKey;
use serde_json::json;
use tokio::time::{sleep, timeout};

use super::chain::Chain;
use super::chain::dispute::{Deployed, MOVE_SECS, PROOF_WINDOW_SECS, SESSION_SECS};
use super::node::{Node, minter_schedule};
use super::operator_share::{FLOOR_UNITS, TRADER_KEY, declare, round_trip};
use crate::clock::Clock;
use crate::custody::StandbyReader;
use crate::dispute::claims::LogClaims;
use crate::dispute::contract::{
    ChallengeState, GameClaim, GameState, SLOTS, challengeCall, challengeCountCall, challengeOfCall, claimableCall,
    decideCall, defendCall, gameAtCall, openSessionCall, sessionAtCall, sessionCountOfCall, stage,
};
use crate::dispute::play::{Deployment, Played, Side};
use crate::log::LogEntry;
use crate::sequencer::Request;
use crate::standby_key::chain::StandbyChain;
use crate::tee::EnclaveKey;
use liar::{Liar, false_word};

sol! {
    function latestSeq() external view returns (uint64);
    function latestRoot() external view returns (bytes32);
    function hasCheckpoint() external view returns (bool);
    function hasCheckpointAt(uint64 seq) external view returns (bool);
    function signerEpoch() external view returns (uint64);
    function checkpointSigner() external view returns (address);
    function balanceOf(address account) external view returns (uint256);
    function bondOf(uint8 kind) external view returns (uint256);
}

/// The store's challenge window: six hours, inside the twelve its terms allow.
const WINDOW_SECS: u64 = 6 * 3_600;
/// The ticks the node sequences between its last posted checkpoint and the close: past 16^4, so the commands dissect
/// in five rounds.
const BULK_TICKS: u64 = 65_600;
/// The challenge's statuses: struck, lost, inconclusive.
const STRUCK: u8 = 2;
const LOST: u8 = 3;
const INCONCLUSIVE: u8 = 4;
/// The bond escrow's kinds: an availability bond, which a publication's deposit is, and a replay bond, which a
/// challenge posts in the escrow and each open defence in the game; the reserved defence posts none.
const AVAILABILITY: u8 = 0;
const REPLAY: u8 = 2;
/// The share of a bond an inconclusive game forfeits, in basis points: the escrow's.
const FORFEIT_BPS: u64 = 2_000;
/// The most micro-steps the scenario looks through for a command's HALT.
const MAX_UNITS: u64 = 4_096;
/// How long a leg of play may take.
const LEG_WAIT: Duration = Duration::from_secs(1_800);

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Anvil and compiled contracts; scripts/dev-replay-dispute.sh runs it"]
async fn dev_scenario_a_false_root_is_struck_and_honest_roots_stand() {
    let _tracing = tracing::subscriber::set_default(
        tracing_subscriber::fmt().with_ansi(false).with_writer(std::io::stderr).finish(),
    );
    let signing = Arc::new(EnclaveKey::generate());
    let deployer = SigningKey::from_slice(&[0x42; 32]).expect("the dev operator key");
    let mut chain = Chain::start_with_availability(&signing, &deployer, WINDOW_SECS).await;
    // Disputes cover logs from `V116` on: the node names the operator's ML-DSA-65 key, so its log runs the latest
    // version (`Chain::hybrid_operator`).
    chain.hybrid_operator = true;
    chain.long_log = true;
    let dispute = chain.deploy_dispute().await;
    let mut node = Node::start_posting_checkpoints(&chain, signing.clone()).await;
    let custody = players::custody(&chain, &node);
    let deployment = players::deployment(&chain, &custody, dispute.game).await;
    let log_heads = chain.availability.expect("the availability contracts").log_heads;
    let reader = StandbyReader::connect_named(&custody, log_heads, "liar").expect("a reader");
    let [liar_a, liar_b, liar_c, trader, opener, relayer] = [2, 3, 4, 5, 6, 7].map(|i| chain.accounts[i]);
    for account in [liar_a, liar_b, liar_c, opener, relayer] {
        players::bonding(&chain, dispute, account).await;
    }

    // MONKEY emissions start at the minter's schedule; the house and a trader hold a million each.
    let schedule = minter_schedule(&chain).await;
    node.advance_to(schedule.start_ms).await;
    chain.mine_at(u64::try_from(schedule.start_ms / 1000).unwrap().max(chain.latest_timestamp().await + 1)).await;
    let applied = (StatusCode::OK, json!({ "type": "admin_applied" }));
    assert_eq!(node.admin(&deployer, AdminCommand::InitEmissions(schedule)).await, applied);
    let trader_key = SigningKey::from_slice(&hex::decode(TRADER_KEY).unwrap()).unwrap();
    chain.fund(None, U256::from(FLOOR_UNITS)).await;
    chain.fund(Some(trader), U256::from(FLOOR_UNITS)).await;
    declare(&node, &trader_key).await;
    let client = AccountId(trader.into());
    node.wait("the deposits to credit", move |e| {
        e.accounts().get(&client).is_some_and(|account| account.balance == Fixed::from_int(1_000_000))
    })
    .await;

    println!("==> 1. an honest checkpoint a liar challenges is defended to the last step; no proof, inconclusive");
    // A checkpoint posted after the move to the emissions' start, so its window is open.
    let before = match chain.view(chain.vault, hasCheckpointCall {}).await {
        true => Some(chain.view(chain.vault, latestSeqCall {}).await),
        false => None,
    };
    let c1 = posted_after(&chain, &mut node, before).await;
    let vault_before = chain.view(chain.usdc, balanceOfCall { account: chain.vault }).await;
    let liar = Liar {
        sends: players::endpoint(&chain, liar_a),
        deployment,
        claims: LogClaims::new(&node.dir),
        honest: (c1, 0),
        contest: false,
        pad: false,
        fork: false,
    };
    let escrow = chain.availability.expect("the escrow").escrow;
    // The escrow keeps a challenge's bond by its id; the amount is the replay bond in force, which a defence posts too.
    let bond = chain.view(escrow, bondOfCall { kind: REPLAY }).await;
    let id = challenge_honest(&chain, dispute, &liar, c1).await;
    let (mut defender, key) = players::defender(&chain, (&node, &signing, &custody), (deployment, relayer), false);
    play_honest(&chain, dispute, (&mut defender, None), (&liar, &reader), (id, stage::COMMANDS)).await;
    // The run that opened the defence ends, as a member's does when it hands its turn over: the process plays on.
    key.send_replace(None);
    println!("    the run holding the key ended; the defence plays on");
    let state = play_honest(&chain, dispute, (&mut defender, None), (&liar, &reader), (id, stage::PROVING)).await;
    assert_eq!(state.stage, stage::PROVING, "both lists posted, proving opened");
    chain.mine_at(state.provingFrom + PROOF_WINDOW_SECS + SESSION_SECS + 1).await;
    defender.poll().await.expect("the defender's poll");
    // Its play, which times the game out, runs as a task of its own.
    defender.settle_plays().await;
    let ended = challenge(&chain, dispute, id).await;
    assert_eq!(ended.status, INCONCLUSIVE, "no proof by the deadlines");
    let store = crate::checkpoints::store::address(AccountId(chain.vault.into()));
    assert!(chain.view(store, hasCheckpointAtCall { seq: c1 }).await, "the checkpoint stands");
    let forfeit = bond * U256::from(FORFEIT_BPS) / U256::from(10_000);
    let vault_after = chain.view(chain.usdc, balanceOfCall { account: chain.vault }).await;
    assert_eq!(vault_after - vault_before, forfeit, "a fifth of the challenger's bond is house capital");
    assert_eq!(claimable(&chain, dispute.game, relayer).await, U256::ZERO, "the reserved defence posted no bond");
    assert_eq!(claimable(&chain, escrow, liar_a).await, bond - forfeit, "the challenger keeps the rest");
    println!(
        "PASS: inconclusive with no proof; checkpoint {c1} stands and {forfeit} of the challenger's bond went to the vault"
    );

    println!(
        "==> 2. the opener stops; the key's next holder takes over, publishes the command a liar asks for and wins"
    );
    let c2 = posted_after(&chain, &mut node, Some(c1)).await;
    let liar = Liar { sends: players::endpoint(&chain, liar_b), honest: (c2, 0), contest: true, ..liar };
    let bond = chain.view(escrow, bondOfCall { kind: REPLAY }).await;
    let id = challenge_honest(&chain, dispute, &liar, c2).await;
    let successor = take_over::successor_relayer(&chain).await;
    let holders = (deployment, relayer, successor);
    let (mut defender, _key) =
        take_over::stop_the_opener(&chain, dispute, (&node, &signing, &custody), holders, (&liar, &reader), id).await;
    let publisher = chain.accounts[8];
    let mut responder = players::responder(&chain, (&node, &custody), chain.availability.unwrap(), publisher);
    let defended_before = claimable(&chain, dispute.game, successor).await;
    let vault_before = chain.view(chain.usdc, balanceOfCall { account: chain.vault }).await;
    let deposit = chain.view(escrow, bondOfCall { kind: AVAILABILITY }).await;
    let players = (&mut defender, Some(&mut responder));
    let state = play_honest(&chain, dispute, players, (&liar, &reader), (id, stage::OVER)).await;
    assert_eq!(state.stage, stage::OVER, "the game ended by its proof");
    assert_eq!(state.defender, successor, "the key's next holder took the defence over");
    assert!(state.requested, "the liar asked for the command's publication");
    let ended = challenge(&chain, dispute, id).await;
    assert_eq!(ended.status, LOST, "the defence won");
    let defended = claimable(&chain, dispute.game, successor).await - defended_before;
    assert_eq!(defended, U256::ZERO, "the reserved defence posted no bond of its own");
    let house = bond * U256::from(FORFEIT_BPS) / U256::from(10_000);
    assert_eq!(
        claimable(&chain, escrow, successor).await,
        bond - house,
        "and the challenger's, less the vault's fifth"
    );
    let vault_after = chain.view(chain.usdc, balanceOfCall { account: chain.vault }).await;
    assert_eq!(vault_after - vault_before, house, "the fifth is house capital");
    let gas = claimable(&chain, dispute.game, publisher).await;
    assert!(gas > U256::ZERO, "the publisher's gas paid");
    assert_eq!(claimable(&chain, dispute.game, liar_b).await + gas, deposit, "the rest of the deposit returned");
    println!(
        "PASS: taken over after half a move; the command published at {gas} of gas; the defence won {}",
        bond - house
    );

    println!("==> 3. a false root at a MONKEY period close is challenged by the watcher and struck");
    round_trip(&node, &trader_key, TradeSide::Buy, "3", "100000", "99700").await;
    // The node's relayer runs dry, so the node posts no checkpoint while it sequences past 16^4 commands.
    let poster = chain.accounts[9];
    chain.rpc("anvil_setBalance", json!([format!("{poster:#x}"), "0x0"])).await;
    chain.mine_at(chain.latest_timestamp().await + 1).await;
    let parent = chain.view(chain.vault, latestSeqCall {}).await;
    let (close, stamp) = close_period(&mut node, schedule.period_end(0)).await;
    assert!(close - parent > 1 << 16, "five rounds of commands: {} past the vault's latest", close - parent);
    let claims = LogClaims::new(&node.dir);
    let honest = claims.command_claims(&[close + 1]).expect("the log's claim after the close").remove(0);
    let false_root = false_word(b"forged root", close);
    players::forge(&chain, &signing, (close, false_root, honest.prefix), stamp).await;
    let mut watcher = players::Watcher::start(&chain, &custody, dispute).await;
    let bond = chain.view(escrow, bondOfCall { kind: REPLAY }).await;
    let differs = [(close, false_root)];
    watcher.step(&chain, &differs, &node.dir).await;
    let id = u64::try_from(chain.view(dispute.game, challengeCountCall {}).await).unwrap();
    let opened = challenge(&chain, dispute, id).await;
    assert_eq!((opened.challenger, opened.seq), (watcher.address, close), "the watcher's challenge");
    let (seq, epoch, posted_at) = (opened.seq, opened.epoch, opened.postedAt);
    let call = defendCall { id: U256::from(id), seq, epoch, postedAt: posted_at, maxBond: bond };
    chain.send(liar_c, dispute.game, call.abi_encode()).await;
    let game = defence_of(&chain, dispute, id, liar_c).await;
    // A second liar defends too, forking the command prefix past the parent onto commands it could publish.
    chain.send(liar_b, dispute.game, call.abi_encode()).await;
    let forked = defence_of(&chain, dispute, id, liar_b).await;
    let units = units(&claims, close);
    let forker = Liar {
        sends: players::endpoint(&chain, liar_b),
        claims: LogClaims::new(&node.dir),
        honest: (parent, 0),
        fork: true,
        ..liar
    };
    let liar = Liar {
        sends: players::endpoint(&chain, liar_c),
        claims,
        honest: (close, units / 2),
        contest: false,
        pad: true,
        fork: false,
        ..forker
    };
    let games = ((&liar, game), (&forker, forked));
    let rounds = play_false(&chain, dispute, &mut watcher, (games, &reader), (&differs, &node.dir)).await;
    assert_eq!(rounds, (5, 8), "five rounds of commands and eight inside the close of {units} micro-steps");
    // The watcher took every forked claim as its own, so the forker narrowed to a command it cannot open.
    let stuck = game_state(&chain, dispute, forked).await;
    // Narrowed to the checkpoint's last command, not to the fork after the parent, where a forker that could publish
    // its forked command would open it.
    assert_eq!((stuck.lo, stuck.hi), (close, close + 1), "the forked claims were the watcher's own");
    assert_eq!(stuck.stage, stage::OPENING, "the forker cannot open: no digest extends its fork to the log's prefix");
    let sessions = two_sessions(&chain, deployment, (&mut watcher, &reader), (game, &differs, &node.dir)).await;
    chain.mine_at((opened.openedAt + MOVE_SECS).max(stuck.due) + 1).await;
    watcher.step(&chain, &differs, &node.dir).await;
    let timed_out = game_state(&chain, dispute, forked).await;
    assert_eq!(timed_out.outcome, crate::dispute::contract::outcome::CHALLENGER_WON, "the forker timed out");
    let ended = challenge(&chain, dispute, id).await;
    assert_eq!(ended.status, STRUCK, "the challenger won");
    assert!(!chain.view(store, hasCheckpointAtCall { seq: close }).await, "the false checkpoint is refused");
    assert_eq!(chain.view(chain.vault, checkpointSignerCall {}).await, Address::ZERO, "the signer retired");
    assert_eq!(claimable(&chain, escrow, watcher.address).await, bond, "the watcher's bond returned");
    let defence = game_state(&chain, dispute, game).await.tail.bond + timed_out.tail.bond;
    assert_eq!(claimable(&chain, dispute.game, watcher.address).await, defence, "and both liars' paid to it");
    let (statement, later) = sessions;
    let decided = decideCall { session: later, statement }.abi_encode();
    assert!(!chain.reverted(opener, deployment.proofs, decided).await.is_empty(), "the later session decides nothing");
    println!(
        "PASS: five rounds of commands and eight inside the close; a forked prefix cannot open; the first of two \
         sessions struck seq {close}"
    );
}

/// Ticks the node a second at a time until the vault holds a checkpoint past `after`, returning its seq.
async fn posted_after(chain: &Chain, node: &mut Node, after: Option<u64>) -> u64 {
    crate::test_support::wait_for("the node to post a later checkpoint", async {
        loop {
            if chain.view(chain.vault, hasCheckpointCall {}).await {
                let latest = chain.view(chain.vault, latestSeqCall {}).await;
                if after.is_none_or(|after| latest > after) {
                    return latest;
                }
            }
            let next = node.clock.now_ms() + 1_000;
            node.advance_to(next).await;
            node.submit(Command::Tick).await;
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
}

/// The liar challenges checkpoint `seq`, which its log reaches, with a false root over the log's prefix, returning the
/// challenge's id.
async fn challenge_honest(chain: &Chain, dispute: Deployed, liar: &Liar, seq: u64) -> u64 {
    let honest = liar.claims.command_claims(&[seq + 1]).expect("the log's claim").remove(0);
    // The node can post another checkpoint after `posted_after` returns. The vault's latest root can then belong to a
    // later seq. The store's record at `seq` holds the root that was posted at `seq`.
    let store = crate::checkpoints::store::address(engine_core::types::AccountId(chain.vault.into_array()));
    let record = chain.view(store, crate::checkpoints::store::checkpointAtCall { seq }).await;
    assert_eq!(honest.root, record.root, "the replay reaches the root posted at its seq");
    let claim = GameClaim { root: false_word(b"challenge", seq), second: honest.prefix };
    let escrow = chain.view(dispute.game, crate::dispute::contract::escrowCall {}).await;
    let bond = chain.view(escrow, bondOfCall { kind: REPLAY }).await;
    let call = challengeCall { seq, epoch: record.epoch, postedAt: record.postedAt, claim, maxBond: bond };
    chain.send(liar.address(), dispute.game, call.abi_encode()).await;
    u64::try_from(chain.view(dispute.game, challengeCountCall {}).await).unwrap()
}

/// The node's defender and availability responder as the scenario builds them.
type NodeDefender = crate::dispute::defend::Defender<StandbyReader, crate::dispute::chain::Endpoint>;
type NodeResponder = crate::availability::Responder<StandbyReader, crate::availability::chain::Endpoint>;

/// Polls the node's defender, its responder and the liar challenging challenge `id` in turn until the reserved
/// defence's game reaches stage `until`, returning its state.
async fn play_honest(
    chain: &Chain,
    dispute: Deployed,
    (defender, mut responder): (&mut NodeDefender, Option<&mut NodeResponder>),
    (liar, reader): (&Liar, &StandbyReader),
    (id, until): (u64, u8),
) -> GameState {
    let game = id * SLOTS;
    let played = async {
        loop {
            defender.poll().await.unwrap_or_else(|e| println!("    the defender's poll failed: {e:#}"));
            if let Some(responder) = responder.as_mut() {
                responder.step().await.unwrap_or_else(|e| println!("    the responder's poll failed: {e:#}"));
            }
            let block = reader.latest().await.expect("an agreed block");
            match liar.play(&block, game).await {
                Ok(Played::Moved(what, _)) => println!("    the liar's {what}"),
                Ok(_) => {}
                Err(e) => println!("    the liar's move failed: {e:#}"),
            }
            let state = game_state(chain, dispute, game).await;
            if state.stage >= until && state.defender != Address::ZERO {
                return state;
            }
            chain.mine_at(chain.latest_timestamp().await + 1).await;
        }
    };
    timeout(LEG_WAIT, played).await.expect("the leg's play within its wait")
}

/// Two liars' games: the liar's and the forker's, each with the game it defends.
type LiarGames<'a> = ((&'a Liar, u64), (&'a Liar, u64));

/// Polls the watcher, the liar defending in `game` and the forker defending in `forked` in turn until the liar's game
/// is proving, returning the liar's rounds of claims between commands and inside the disputed command.
async fn play_false(
    chain: &Chain,
    dispute: Deployed,
    watcher: &mut players::Watcher,
    (((liar, game), (forker, forked)), reader): (LiarGames<'_>, &StandbyReader),
    (differs, copy): (&[(u64, B256)], &std::path::Path),
) -> (u32, u32) {
    let played = async {
        let mut rounds = (0, 0);
        loop {
            let before = game_state(chain, dispute, game).await;
            if before.stage == stage::PROVING {
                return rounds;
            }
            let block = reader.latest().await.expect("an agreed block");
            match liar.play(&block, game).await {
                Ok(Played::Moved("post", _)) if before.stage == stage::COMMANDS => rounds.0 += 1,
                Ok(Played::Moved("open" | "post", _)) => rounds.1 += 1,
                Ok(_) => {}
                Err(e) => println!("    the liar's move failed: {e:#}"),
            }
            if let Err(e) = forker.play(&block, forked).await {
                println!("    the forker's move failed: {e:#}");
            }
            watcher.step(chain, differs, copy).await;
        }
    };
    timeout(LEG_WAIT, played).await.expect("the leg's play within its wait")
}

/// Two verification sessions of `game`'s last step: the watcher's, then one another account opens beside it with the
/// same statement. The watcher proves in the first, which decides. Returns the statement and the later session.
async fn two_sessions(
    chain: &Chain,
    deployment: Deployment,
    (watcher, reader): (&mut players::Watcher, &StandbyReader),
    (game, differs, copy): (u64, &[(u64, B256)], &std::path::Path),
) -> (alloy::primitives::Bytes, U256) {
    let dispute = Deployed { game: deployment.game };
    watcher.step(chain, differs, copy).await;
    let state = game_state(chain, dispute, game).await;
    let challenge = challenge(chain, dispute, game / SLOTS).await;
    let claims = LogClaims::new(copy);
    let side = Side { deployment, claims: &claims, prover: None, publishes: false };
    let block = reader.latest().await.expect("an agreed block");
    let sends = players::endpoint(chain, chain.accounts[6]);
    let statement = side.step(&block, &sends, game, &state, &challenge).await.expect("the step").statement;
    // The proofs contract lists the sessions of each statement of a game apart.
    let hash = alloy::primitives::keccak256(&statement);
    let sessions =
        async || chain.view(deployment.proofs, sessionCountOfCall { game: U256::from(game), statement: hash }).await;
    assert_eq!(sessions().await, U256::from(1), "the watcher's session");
    let call = openSessionCall { game: U256::from(game), statement: statement.clone().into() };
    chain.send(chain.accounts[6], deployment.proofs, call.abi_encode()).await;
    assert_eq!(sessions().await, U256::from(2), "a second session");
    let index = U256::from(1);
    let later = chain.view(deployment.proofs, sessionAtCall { game: U256::from(game), statement: hash, index }).await;
    for _ in 0..2 {
        watcher.step(chain, differs, copy).await;
    }
    assert_eq!(game_state(chain, dispute, game).await.stage, stage::OVER, "the first session decided");
    (statement.into(), later)
}

/// Challenge `id`.
async fn challenge(chain: &Chain, dispute: Deployed, id: u64) -> ChallengeState {
    chain.view(dispute.game, challengeOfCall { id: U256::from(id) }).await
}

/// Game `game`'s state.
async fn game_state(chain: &Chain, dispute: Deployed, game: u64) -> GameState {
    GameState::from(chain.view(dispute.game, gameAtCall { game: U256::from(game) }).await)
}

/// What `contract`, the game or the bond escrow, holds for `recipient` to claim.
async fn claimable(chain: &Chain, contract: Address, recipient: Address) -> U256 {
    chain.view(contract, claimableCall { recipient }).await
}

/// The game of challenge `id` that `defender` defends.
async fn defence_of(chain: &Chain, dispute: Deployed, id: u64, defender: Address) -> u64 {
    for game in id * SLOTS..(id + 1) * SLOTS {
        if game_state(chain, dispute, game).await.defender == defender {
            return game;
        }
    }
    panic!("{defender} defends no game of challenge {id}")
}

/// Sequences `BULK_TICKS` ticks at the node's present time, each handed to the sequencer without awaiting it, then
/// moves the node to `end`, the MONKEY period's end, and ticks, closing it. Returns the close's seq and stamp.
async fn close_period(node: &mut Node, end: engine_core::types::Millis) -> (u64, u64) {
    for _ in 0..BULK_TICKS {
        node.state.tx.send(Request::Submit { cmd: Command::Tick, reply: None }).await.unwrap();
    }
    // Awaited, so every tick is stamped before the clock moves to the period's end.
    node.submit(Command::Tick).await;
    node.advance_to(end).await;
    // The close is this tick's, or a tick the sequencer stamps before it for the period's end.
    node.submit(Command::Tick).await;
    let allocated = |events: &[Event]| events.iter().any(|event| matches!(event, Event::EmissionAllocated { .. }));
    let close = crate::test_support::log_entries(&node.dir).into_iter().rev().find_map(|entry| match entry {
        LogEntry::Command(command) if command.events.as_deref().is_some_and(allocated) => {
            Some((command.sequenced.seq, command.sequenced.ts))
        }
        _ => None,
    });
    let (seq, stamp) = close.expect("the close in the log");
    (seq, u64::try_from(stamp).expect("a stamp after 1970"))
}

/// The micro-steps the command at `seq` takes to HALT, at most `MAX_UNITS`: the first step whose claim the next repeats,
/// as a step from HALT is the identity.
fn units(claims: &LogClaims, seq: u64) -> u64 {
    let (mut engine, _, disputed) = claims.before(seq).expect("the log replays to the command");
    let steps: Vec<u64> = (1..=MAX_UNITS + 1).collect();
    let at = disputed.claims(&mut engine, &steps).expect("the command's claims");
    let halted = (0..at.len() - 1).find(|&i| at[i] == at[i + 1]).expect("the command halts within MAX_UNITS");
    let units = u64::try_from(halted).unwrap() + 1;
    assert!(units >= 2, "the close takes more than one micro-step: {units}");
    units
}
