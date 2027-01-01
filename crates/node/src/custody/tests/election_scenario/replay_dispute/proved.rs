//! This module is the replay dispute's proved scenario, which `scripts/dev-replay-proof.sh` runs on a machine that can
//! prove a step. Such a machine has tens of GiB of memory and many cores. On Anvil, the game's verifier is the deployed
//! `Sp1StepVerifier`, and the release record sets the release guest's program for the vault's current release. The
//! scenario checks:
//!
//! 1. a dev node posts its checkpoints and has a trader lose a round trip. Its relayer then runs dry. A checkpoint
//!    signed with the node's key, over the log's prefix and with a false root at the round trip's last command, is
//!    posted;
//! 2. the watcher challenges it and a liar defends it, and the game narrows to one micro-step of that command;
//! 3. the watcher proves the step with the local backend, `engine-guest` and the release's guest, feeds the proof's
//!    transactions to the verifier, and decides the game: the checkpoint is struck with its signer;
//! 4. the same input, proved again, states the same statement.
//!
//! It prints the proof's time and, when the script wraps `engine-guest` in GNU time, its peak memory, and the gas the
//! verifier's transactions took. The script sets `REPLAY_PROOF_ENGINE_GUEST`, `REPLAY_PROOF_GUEST` and
//! `REPLAY_PROOF_WORK`. With `REPLAY_PROOF_CLOUD_IMAGE`, which `scripts/dev-cloud-prover.sh` sets to a prover image of
//! that guest, the watcher proves on the cloud backend over a loopback stand-in for the cloud's APIs (`cloud`).

mod cloud;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use alloy::primitives::{Address, B256, U64, U256, keccak256};
use alloy::sol_types::SolCall;
use engine_core::Fixed;
use engine_core::types::{AccountId, Side as TradeSide};
use k256::ecdsa::SigningKey;
use serde_json::json;
use tokio::time::{sleep, timeout};

use super::super::chain::Chain;
use super::super::chain::dispute::{Deployed, MOVE_SECS, PROOF_WINDOW_SECS, SESSION_SECS, StepVerifier};
use super::super::node::Node;
use super::super::operator_share::{FLOOR_UNITS, TRADER_KEY, declare, round_trip};
use super::liar::{Liar, false_word};
use super::{
    STRUCK, WINDOW_SECS, challenge, checkpointSignerCall, defence_of, game_state, hasCheckpointAtCall, latestSeqCall,
    posted_after, units,
};
use crate::config::{LocalProver, ProverSection};
use crate::custody::StandbyReader;
use crate::dispute::claims::LogClaims;
use crate::dispute::contract::{bondOfCall, challengeCountCall, defendCall, escrowCall, kind, stage};
use crate::dispute::play::{Played, Side};
use crate::dispute::prove::queue::Backend;
use crate::log::LogEntry;
use crate::standby_key::chain::StandbyChain;
use crate::tee::EnclaveKey;

/// The block gas limit that the proved scenario's chain runs at, 100 million. That is above the 32 million an Arbitrum
/// block holds, so the verifier's transactions, each with its margin, are mined whole.
const BLOCK_GAS: u64 = 100_000_000;
/// How long the step's proof and its verification may take, which is the game's proof window and one session. The
/// chain's time moves slower than the wall clock's while the watcher polls, so the proof's own time limit, read from
/// the window, is no shorter.
const PROOF_WAIT: Duration = Duration::from_secs(PROOF_WINDOW_SECS + SESSION_SECS);
/// How long the dissection may take.
const PLAY_WAIT: Duration = Duration::from_secs(1_800);

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Anvil, compiled contracts, the release's guest, engine-guest and about 64 GiB; \
            scripts/dev-replay-proof.sh runs it"]
async fn dev_scenario_a_false_root_is_struck_with_a_proof_of_the_releases_guest() {
    let _tracing = tracing::subscriber::set_default(
        tracing_subscriber::fmt().with_ansi(false).with_writer(std::io::stderr).finish(),
    );
    let path = |name: &str| PathBuf::from(std::env::var(name).unwrap_or_else(|_| panic!("{name} names a path")));
    let (engine_guest, guest, work) =
        (path("REPLAY_PROOF_ENGINE_GUEST"), path("REPLAY_PROOF_GUEST"), path("REPLAY_PROOF_WORK"));
    let local = |work_dir: PathBuf| LocalProver {
        engine_guest: engine_guest.clone(),
        guests: vec![guest.clone()],
        work_dir,
        at_once: std::num::NonZeroUsize::MIN,
    };
    let programs = crate::dispute::prove::local::Local::new(&local(work.join("first"))).programs().await.unwrap();
    let program = programs[0];
    println!("==> the release's guest {} has program hash {program}", guest.display());
    let cloud = match std::env::var("REPLAY_PROOF_CLOUD_IMAGE") {
        Ok(image) => Some(cloud::Cloudy::start(&work.join("cloud"), program, image).await),
        Err(_) => None,
    };

    let signing = Arc::new(EnclaveKey::generate());
    let deployer = SigningKey::from_slice(&[0x42; 32]).expect("the dev operator key");
    let mut chain = Chain::start_with_availability(&signing, &deployer, WINDOW_SECS).await;
    chain.hybrid_operator = true;
    chain.rpc("evm_setBlockGasLimit", json!([format!("{BLOCK_GAS:#x}")])).await;
    let dispute = chain.deploy_dispute_with(StepVerifier::Sp1 { program }).await;
    let mut node = Node::start_posting_checkpoints(&chain, signing.clone()).await;
    let custody = super::players::custody(&chain, &node);
    let deployment = super::players::deployment(&chain, &custody, dispute.game).await;
    let log_heads = chain.availability.expect("the availability contracts").log_heads;
    let reader = StandbyReader::connect_named(&custody, log_heads, "liar").expect("a reader");
    let liar_account = chain.accounts[3];
    super::players::bonding(&chain, dispute, liar_account).await;

    println!("==> 1. a trader loses a round trip, and a false root over its last command is posted");
    let trader_key = SigningKey::from_slice(&hex::decode(TRADER_KEY).unwrap()).unwrap();
    let trader = Address::from(engine_core::eip712::address(trader_key.verifying_key()).0);
    chain.fund(None, U256::from(FLOOR_UNITS)).await;
    chain.fund(Some(trader), U256::from(FLOOR_UNITS)).await;
    declare(&node, &trader_key).await;
    let client = AccountId(trader.into());
    node.wait("the deposits to credit", move |e| {
        e.accounts().get(&client).is_some_and(|account| account.balance == Fixed::from_int(1_000_000))
    })
    .await;
    posted_after(&chain, &mut node, None).await;
    let poster = chain.accounts[9];
    chain.rpc("anvil_setBalance", json!([format!("{poster:#x}"), "0x0"])).await;
    chain.mine_at(chain.latest_timestamp().await + 1).await;
    let parent = chain.view(chain.vault, latestSeqCall {}).await;
    round_trip(&node, &trader_key, TradeSide::Buy, "3", "100000", "99700").await;
    let (seq, stamp) = last_command(&node.dir);
    assert!(seq > parent, "the round trip is past the vault's latest checkpoint, {parent}");
    let claims = LogClaims::new(&node.dir);
    let honest = claims.command_claims(&[seq + 1]).expect("the log's claim after the round trip").remove(0);
    let false_root = false_word(b"forged root", seq);
    super::players::forge(&chain, &signing, (seq, false_root, honest.prefix), stamp).await;

    println!("==> 2. the watcher challenges it, a liar defends it, and the game narrows to one micro-step");
    let prover = ProverSection::Local(local(work.join("first")));
    let mut watcher = super::players::Watcher::start_proving(&chain, &custody, dispute, Some(prover)).await;
    if let Some(cloud) = &cloud {
        watcher.disputes.prove_with(cloud.prover());
    }
    let differs = [(seq, false_root)];
    watcher.step(&chain, &differs, &node.dir).await;
    let id = u64::try_from(chain.view(dispute.game, challengeCountCall {}).await).unwrap();
    let opened = challenge(&chain, dispute, id).await;
    assert_eq!((opened.challenger, opened.seq), (watcher.address, seq), "the watcher's challenge");
    let escrow = chain.view(dispute.game, escrowCall {}).await;
    let bond = chain.view(escrow, bondOfCall { kind: kind::REPLAY }).await;
    let (epoch, posted_at) = (opened.epoch, opened.postedAt);
    let call = defendCall { id: U256::from(id), seq: opened.seq, epoch, postedAt: posted_at, maxBond: bond };
    chain.send(liar_account, dispute.game, call.abi_encode()).await;
    let game = defence_of(&chain, dispute, id, liar_account).await;
    let units = units(&claims, seq);
    let liar = Liar {
        sends: super::players::endpoint(&chain, liar_account),
        deployment,
        claims: LogClaims::new(&node.dir),
        honest: (seq, units / 2),
        contest: false,
        pad: false,
        fork: false,
    };
    narrow(&chain, dispute, &mut watcher, (&liar, game, &reader), (&differs, &node.dir)).await;
    let state = game_state(&chain, dispute, game).await;
    assert_eq!((state.commandSeq, state.lo), (seq, units / 2), "narrowed to the liar's first false micro-step");
    let side = Side { deployment, claims: &claims, prover: None, publishes: false };
    let block = reader.latest().await.expect("an agreed block");
    let sends = super::players::endpoint(&chain, chain.accounts[6]);
    let challenged = challenge(&chain, dispute, id).await;
    let step = side.step(&block, &sends, game, &state, &challenged).await.expect("the step's input");

    println!("==> 3. the watcher proves the step with the release's guest, and the verifier decides");
    let from_block = chain_number(&chain).await;
    let began = Instant::now();
    timeout(PROOF_WAIT, async {
        while game_state(&chain, dispute, game).await.stage != stage::OVER {
            watcher.step(&chain, &differs, &node.dir).await;
            sleep(Duration::from_secs(2)).await;
        }
    })
    .await
    .expect("the game decided within its wait");
    let decided = began.elapsed();
    let first = match &cloud {
        None => work.join("first"),
        Some(_) => work.join("cloud").join("first"),
    };
    let first = first.join(hex::encode(keccak256(&step.statement)));
    let log = match &cloud {
        None => first.join("prove.log"),
        Some(cloud) => cloud.log(&step.statement),
    };
    let (count, most, total) = verifier_gas(&chain, deployment.proofs, from_block).await;
    println!("    decided {} s after proving began; {}", decided.as_secs(), proved(&log));
    println!("    {count} transactions to the verifier, the most {most} gas, {total} in all");
    let outcome = game_state(&chain, dispute, game).await.outcome;
    assert_eq!(outcome, crate::dispute::contract::outcome::CHALLENGER_WON, "the challenger's proof won");
    // The challenge settles once its defences' time has passed and its every game has ended.
    chain.mine_at(opened.openedAt + MOVE_SECS + 1).await;
    watcher.step(&chain, &differs, &node.dir).await;
    let ended = challenge(&chain, dispute, id).await;
    assert_eq!(ended.status, STRUCK, "the challenge struck the checkpoint");
    let store = crate::checkpoints::store::address(AccountId(chain.vault.into()));
    assert!(!chain.view(store, hasCheckpointAtCall { seq }).await, "the false checkpoint is refused");
    assert_eq!(chain.view(chain.vault, checkpointSignerCall {}).await, Address::ZERO, "the signer retired");

    println!("==> 4. the same input proved again states the same statement");
    let input = match &cloud {
        None => std::fs::read(first.join("input")).ok(),
        Some(cloud) => cloud.input(&step.statement),
    };
    assert_eq!(input.expect("the first proof's input"), step.input, "the same input");
    let limit = tokio::sync::watch::channel(tokio::time::Instant::now() + PROOF_WAIT).1;
    let proof = match &cloud {
        None => {
            crate::dispute::prove::local::Local::new(&local(work.join("again"))).prove(Arc::new(step), program, limit)
        }
        Some(cloud) => cloud.backend("again").prove(Arc::new(step), program, limit),
    };
    let proof = proof.await.expect("the second proof");
    let statement = std::fs::read(first.join("parts/meta.json")).expect("the first proof's parts");
    let statement: serde_json::Value = serde_json::from_slice(&statement).unwrap();
    assert_eq!(format!("0x{}", hex::encode(&proof.statement)), statement["statement"], "the same statement");
    if let Some(cloud) = &cloud {
        cloud.check_clean();
        println!("PASS: each proof fell back from the GPU type to the CPU type, and no instance is left running");
    }
    println!("PASS: the false root at seq {seq} was struck by a proof of the release's guest, proved twice alike");
}

/// Polls the liar defending `game` and the watcher in turn until the game is proving.
async fn narrow(
    chain: &Chain,
    dispute: Deployed,
    watcher: &mut super::players::Watcher,
    (liar, game, reader): (&Liar, u64, &StandbyReader),
    (differs, copy): (&[(u64, B256)], &Path),
) {
    let played = async {
        while game_state(chain, dispute, game).await.stage != stage::PROVING {
            let block = reader.latest().await.expect("an agreed block");
            match liar.play(&block, game).await {
                Ok(Played::Moved(what, _)) => println!("    the liar's {what}"),
                Ok(_) => {}
                Err(e) => println!("    the liar's move failed: {e:#}"),
            }
            watcher.step(chain, differs, copy).await;
        }
    };
    timeout(PLAY_WAIT, played).await.expect("the game narrowed within its wait");
}

/// Returns the sequence number and timestamp of the log's last command.
fn last_command(dir: &Path) -> (u64, u64) {
    let last = crate::test_support::log_entries(dir).into_iter().rev().find_map(|entry| match entry {
        LogEntry::Command(command) => Some((command.sequenced.seq, command.sequenced.ts)),
        _ => None,
    });
    let (seq, stamp) = last.expect("a command in the log");
    (seq, u64::try_from(stamp).expect("a stamp after 1970"))
}

/// Returns the chain's latest block number.
async fn chain_number(chain: &Chain) -> u64 {
    let number: U64 = chain.provider.request("eth_blockNumber", ()).await.unwrap();
    number.to()
}

/// Returns the count of the transactions sent since block `from` to the verifier of the sessions of the proofs contract
/// `proofs`, the most gas one took, and the gas they took in all.
async fn verifier_gas(chain: &Chain, proofs: Address, from: u64) -> (u64, u64, u64) {
    let verifier: Address = chain.view(proofs, crate::dispute::contract::verifierCall {}).await;
    let (mut count, mut most, mut total) = (0, 0, 0);
    for number in from..=chain_number(chain).await {
        let block: serde_json::Value =
            chain.provider.request("eth_getBlockByNumber", (U64::from(number), true)).await.unwrap();
        for tx in block["transactions"].as_array().into_iter().flatten() {
            if tx["to"].as_str().and_then(|to| to.parse::<Address>().ok()) != Some(verifier) {
                continue;
            }
            let receipt: serde_json::Value =
                chain.provider.request("eth_getTransactionReceipt", (tx["hash"].clone(),)).await.unwrap();
            let gas = u64::from_str_radix(receipt["gasUsed"].as_str().unwrap().trim_start_matches("0x"), 16).unwrap();
            (count, most, total) = (count + 1, most.max(gas), total + gas);
        }
    }
    (count, most, total)
}

/// Returns what the proof's log at `log` says of the proof. That is `engine-guest prove`'s line with its setup and
/// proving times, and the peak memory that GNU time printed, where the script wrapped the tool in it.
fn proved(log: &Path) -> String {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let line = text.lines().find(|line| line.contains("\"prove_s\"")).unwrap_or("no proving line");
    let peak = text.lines().find(|line| line.contains("Maximum resident set size")).unwrap_or("no peak memory");
    format!("{line}; {}", peak.trim())
}
