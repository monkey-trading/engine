//! The guest dev scenario's dev node (`scripts/dev-guest.sh`): a dev node on deterministic time, its keys sealed for a
//! release under the mock TEE, trades BTC through the signed order route, and every checkpoint its log holds binds that
//! release beside no turn. `guest_inputs::write` binds each step's statement to the deployment and release of the
//! checkpoint covering it. With `GUEST_SCENARIO_DIR` set, the log, the release and three steps to prove, the order's
//! dispatch, the BTC price and the order's halt, are kept there for the script, which writes their guest inputs with
//! `engine guest-inputs`, proves them on the CPU and verifies each natively under the release's program.

use alloy::primitives::Address;
use engine_core::deposits::CustodyCheckpoint;
use engine_core::eip712::B256;
use engine_core::guest::{Selection, Statement};
use engine_core::machine::{Continuation, Phase};
use engine_core::types::MarketId;

use super::earned_leverage::wait;
use super::spreads::{fill_event, price};
use super::*;
use crate::log::CommandEntry;
use crate::micro_steps::{input_of, step_command};
use crate::tee::keys::KeySet;
use crate::tee::sealing::{KeyStore, MockSealer};

const BTC: MarketId = 1;
/// The mock TEE's launch measurement and the config hash the keys are sealed for, which name the release.
const LAUNCH_DIGEST: [u8; 48] = [0x47; 48];
const CONFIG: [u8; 32] = [0xc5; 32];
const GENERATION: u64 = 2;

#[tokio::test(flavor = "multi_thread")]
async fn dev_scenario_a_dev_nodes_log_whose_checkpoints_bind_its_release() {
    let kept = std::env::var_os("GUEST_SCENARIO_DIR").map(std::path::PathBuf::from);
    let sealer = MockSealer { launch_digest: LAUNCH_DIGEST };
    let keys = scratch_dir("guest-dev-scenario-keys");
    let store = Arc::new(KeyStore::create(&keys, &sealer, CONFIG, GENERATION, KeySet::generate().unwrap()).unwrap());
    let release = B256::from(store.release().id());
    let genesis = crate::test_support::dev_config_with_fixtures().genesis;
    // Gated, as under EVM custody, so its checkpoints are the v3 ones the vault takes.
    let flags = (true, true, true);
    let node =
        Node::start_sealed("guest-dev-scenario", flags, &genesis, ProtocolVersion::LATEST, false, Some(store)).await;
    // The collateral reconciled, as the checkpoint worker reports it, so the gate signs.
    let healthy = sequencer::Request::CheckpointStatus {
        posted: None,
        latest: None,
        health: Some(crate::checkpoints::Health::Healthy),
        lifecycle: None,
    };
    node.state.tx.send(healthy).await.unwrap();
    // A finalised custody frontier, as the custody watcher records one, so the gate signs over the deposits after it.
    let frontier = CustodyCheckpoint { block: 1, block_hash: B256::repeat_byte(0x10), deposit_count: 0 };
    let events = node.state.submit(Command::CustodyFinalised(frontier)).await.unwrap();
    assert!(!events.iter().any(|event| matches!(event, Event::AdminRejected { .. })), "{events:?}");

    println!("==> a wallet opens and closes a BTC long across two prices");
    let trader = key(0x91);
    node.onboard(&trader).await;
    price(&node, BTC, "100000").await;
    fill_event(&node, &trader, BTC, Side::Buy, "0.5", "100000").await;
    wait(&node, 1_000).await;
    price(&node, BTC, "100100").await;
    fill_event(&node, &trader, BTC, Side::Sell, "0.5", "100100").await;

    println!("==> every checkpoint binds the release {release} beside no turn");
    let entries = covered(&node).await;
    let checkpoints: Vec<_> = entries
        .iter()
        .filter_map(|entry| match entry {
            LogEntry::Checkpoint(checkpoint) => Some((
                checkpoint.seq,
                checkpoint.v3.unwrap_or_else(|| panic!("checkpoint {} is not v3", checkpoint.seq)),
            )),
            _ => None,
        })
        .collect();
    assert!(!checkpoints.is_empty(), "the log holds checkpoints");
    for (_, v3) in &checkpoints {
        let assignment = v3.assignment;
        assert_eq!((assignment.turn, assignment.release, assignment.generation), (0, release, GENERATION));
    }

    println!("==> each step's statement binds the deployment and the release of the checkpoint covering it");
    let inputs = scratch_dir("guest-dev-scenario-inputs");
    std::fs::create_dir_all(&inputs).unwrap();
    let written = crate::guest_inputs::write(&node.dir, &inputs, Selection::EachKind, Address::ZERO).unwrap();
    assert!(written.iter().any(|step| step.kind == "dispatch"), "{} inputs", written.len());
    for step in &written {
        let binding = Statement::decode(&step.statement).unwrap().binding;
        assert_eq!((binding.chain_id, binding.vault, binding.release), (31_337, Address::from(VAULT.0), release));
    }
    let commands: Vec<&CommandEntry> = entries
        .iter()
        .filter_map(|entry| if let LogEntry::Command(command) = entry { Some(command) } else { None })
        .collect();
    let order = commands.iter().find(|c| matches!(c.sequenced.cmd, Command::AccessOrder { .. })).unwrap();
    let quote = commands.iter().find(|c| matches!(c.sequenced.cmd, Command::Prices { .. })).unwrap();
    let units = units_of(&commands, order.sequenced.seq);
    let dispatch = units.iter().find(|(_, phase)| *phase == Phase::Dispatch).unwrap().0;
    let halt = units.last().unwrap().0;
    let priced = units_of(&commands, quote.sequenced.seq).iter().find(|(_, phase)| *phase == Phase::Prices).unwrap().0;
    let steps = [(order.sequenced.seq, dispatch), (quote.sequenced.seq, priced), (order.sequenced.seq, halt)];

    let Some(out) = kept else { return };
    let log = out.join("log");
    std::fs::create_dir_all(&log).unwrap();
    for file in std::fs::read_dir(&node.dir).unwrap() {
        let file = file.unwrap();
        if file.file_type().unwrap().is_file() {
            std::fs::copy(file.path(), log.join(file.file_name())).unwrap();
        }
    }
    std::fs::write(out.join("release"), release.to_string()).unwrap();
    let named: String = steps.iter().map(|(seq, unit)| format!("{seq}:{unit}\n")).collect();
    std::fs::write(out.join("steps"), named).unwrap();
    println!("PASS: the dev node's log, {} checkpoints binding {release}, is in {}", checkpoints.len(), log.display());
}

/// The log's entries once it holds a checkpoint at or past the last command the trading left, the clock moved a
/// millisecond at a time, each move a command, until the sequencer writes one, which it does every few commands.
async fn covered(node: &Node) -> Vec<LogEntry> {
    let last = node.state.query(Engine::last_seq).await.unwrap().expect("commands");
    for _ in 0..100 {
        let entries = node.entries();
        if entries.iter().any(|entry| matches!(entry, LogEntry::Checkpoint(checkpoint) if checkpoint.seq >= last)) {
            return entries;
        }
        node.move_time(1).await;
    }
    panic!("no checkpoint covers seq {last}");
}

/// Each unit of the command at `seq` of `commands`, from the first, with the phase it runs in, from a replay of the
/// commands before it.
fn units_of(commands: &[&CommandEntry], seq: u64) -> Vec<(u64, Phase)> {
    let mut engine = Engine::new();
    for command in commands.iter().take_while(|command| command.sequenced.seq < seq) {
        step_command(&mut engine, command).unwrap();
    }
    let command = commands.iter().find(|command| command.sequenced.seq == seq).unwrap();
    let (input, chunked) = input_of(command).unwrap();
    let mut continuation = Continuation::init(seq, command.sequenced.ts, input.commitment(), chunked);
    let mut units = Vec::new();
    while continuation.halted().is_none() {
        let unit = continuation.units();
        let report;
        (continuation, report) = engine.step(continuation, &input).unwrap();
        units.push((unit, report.phase));
    }
    units
}
