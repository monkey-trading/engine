//! The custody indexes dev scenario (`scripts/dev-custody-indexes.sh`): a dev node on deterministic time at `V118`
//! holds 5,000 receipts above the finalised frontier and restarts onto the latest version, whose activation builds the
//! committed custody indexes over them one receipt a unit. A credit, a reversal and a replacement then read only their
//! own receipts, by the read tracker's record; a frontier advance and a reorganisation apply; `engine replay
//! --micro-steps` replays every command, the activation's units among them, to the events, digests and roots the log
//! holds; `engine replay --micro-steps --witness` proves every unit after the activation from its witness; and a
//! restart and a whole replay reach the same root.

use std::collections::BTreeMap;

use alloy::primitives::B256;
use engine_core::command::{AdminCommand, Sequenced};
use engine_core::deposits::{CustodyCheckpoint, DepositBeneficiary, DepositReceipt, DepositUpdate, ReceiptMove};
use engine_core::machine::{Continuation, Read, ReadMode};

use super::micro_steps::declaration;
use super::*;
use crate::log::CommandEntry;
use crate::micro_steps;

/// The receipts above the finalised frontier.
const RECEIPTS: u64 = 5_000;
/// The finalised frontier's block, below every receipt's.
const FRONTIER_BLOCK: u64 = 1_000;
/// The collections a custody command reads receipts through, none of which it may read whole.
/// The missing-id runs and their principal (`custody_missing`, `custody_unheld`) are walked by the exit terms' refresh:
/// only reversals and skipped ids add to them, and each frontier advance prunes them.
const RECEIPT_SETS: [&str; 11] = [
    "deposits",
    "deposit_transactions",
    "credited_refs",
    "legacy_deposits",
    "pending_deposits",
    "held_deposits",
    "custody_above",
    "custody_by_id",
    "custody_pending",
    "custody_holds",
    "custody_legacy",
];

#[tokio::test(flavor = "multi_thread")]
async fn dev_scenario_custody_commands_read_only_their_own_receipts() {
    let genesis = dev_config().genesis;
    let mut node = Node::start_from("custody-indexes", true, true, false, &genesis, ProtocolVersion::V118).await;

    println!("==> 1. {RECEIPTS} deposits sit above the finalised frontier under V118");
    let frontier = CustodyCheckpoint { block: FRONTIER_BLOCK, block_hash: B256::repeat_byte(0x10), deposit_count: 0 };
    let events = node.state.submit(Command::CustodyFinalised(frontier)).await.unwrap();
    assert!(!events.iter().any(|event| matches!(event, Event::AdminRejected { .. })), "{events:?}");
    let holder = AccountId([0x51; 20]);
    for id in 0..RECEIPTS {
        let update = DepositUpdate::Credit { receipt: receipt(id, FRONTIER_BLOCK + 1 + id, id as u8, holder, id) };
        let events = node.state.submit(Command::CustodyDeposit(Box::new(update))).await.unwrap();
        assert!(events.iter().any(|event| matches!(event, Event::CustodyDepositChanged { .. })), "{events:?}");
    }
    let coverage = node.state.query(Engine::custody_deposit_coverage).await.unwrap();
    assert_eq!(coverage, Some(RECEIPTS));

    println!(
        "==> 2. the node restarts onto the latest version, whose activation builds the indexes one receipt a unit"
    );
    restart_onto_latest(&mut node, &genesis).await;
    assert_eq!(node.state.query(Engine::protocol_version).await.unwrap(), ProtocolVersion::LATEST);
    assert_eq!(node.state.query(Engine::custody_deposit_coverage).await.unwrap(), coverage);
    let activation = seq_where(
        &node,
        |cmd| matches!(cmd, Command::Admin(AdminCommand::ActivateProtocol { version }) if *version == ProtocolVersion::LATEST),
    );

    println!("==> 3. a credit, a reversal and a replacement read only their own receipts");
    let client = bodies::key(0x61);
    let account = eip712::address(client.verifying_key());
    let key = client.clone();
    let declared = node.state.query(move |engine| declaration(engine, &key)).await.unwrap();
    assert!(matches!(node.state.submit(declared).await.unwrap()[..], [Event::EligibilityAttested { .. }]));
    let fresh = receipt(100_000, 50_000, 0xf0, account, 0xf0);
    let credited = screened_credit(&node, &fresh, account).await;
    let observed_at_seq = revision(&node, &fresh).await;
    let reverse = Command::CustodyDeposit(Box::new(DepositUpdate::Reverse { receipt: fresh.clone(), observed_at_seq }));
    let reversed = submitted(&node, reverse).await;
    let again = DepositReceipt { block: fresh.block + 10, block_hash: B256::repeat_byte(0xf1), ..fresh.clone() };
    screened_credit(&node, &again, account).await;
    let onward = DepositReceipt { block: again.block + 10, block_hash: B256::repeat_byte(0xf2), ..again.clone() };
    let replace = DepositUpdate::Replace {
        receipt: again.clone(),
        observed_at_seq: revision(&node, &again).await,
        replacement: onward.clone(),
        replacement_reversed_at_seq: None,
    };
    let replaced = submitted(&node, Command::CustodyDeposit(Box::new(replace))).await;
    let commands = commands(&node);
    for (name, seq) in [("credit", credited), ("reversal", reversed), ("replacement", replaced)] {
        let reads = reads_of(&commands, seq);
        let (keys, receipts_read) = own_reads(&reads, &format!("{}", fresh.tx_hash), name);
        println!("    the {name}, seq {seq}: {} reads, {receipts_read} of receipts, all by key", reads.len());
        assert!(keys > 0, "the {name} reads its own receipt");
    }

    println!("==> 4. a frontier advance and a reorganisation apply");
    for id in 0..2 {
        let pending = receipt(id, FRONTIER_BLOCK + 1 + id, id as u8, holder, id);
        let observed_at_seq = revision(&node, &pending).await;
        let finalise = DepositUpdate::Finalise { receipt: pending, observed_at_seq };
        submitted(&node, Command::CustodyDeposit(Box::new(finalise))).await;
    }
    let advanced =
        CustodyCheckpoint { block: FRONTIER_BLOCK + 2, block_hash: B256::repeat_byte(0x11), deposit_count: 2 };
    submitted(&node, Command::CustodyFinalised(advanced)).await;
    assert_eq!(node.state.query(Engine::custody_checkpoint).await.unwrap(), Some(advanced));
    let mut moves = Vec::new();
    for id in [RECEIPTS - 2, RECEIPTS - 1] {
        let orphan = receipt(id, FRONTIER_BLOCK + 1 + id, id as u8, holder, id);
        let replacement = DepositReceipt { deposit_id: id + 2, block: orphan.block + 10, ..orphan.clone() };
        let observed_at_seq = revision(&node, &orphan).await;
        moves.push(ReceiptMove {
            receipt: orphan,
            observed_at_seq,
            replacement,
            replacement_reversed_at_seq: None,
            payer: None,
            evidence: None,
        });
    }
    let reorganisation = submitted(&node, Command::CustodyReorganisation { moves }).await;

    println!("==> 5. engine replay --micro-steps replays every command unit by unit to its events, digest and roots");
    let mut stepped = BTreeMap::new();
    let replayed = micro_steps::replay(&node.dir, |command| {
        stepped.insert(command.seq, command.clone());
    })
    .expect("every command replays unit by unit");
    let built = &stepped[&activation];
    println!("    {replayed} commands; the activation, seq {activation}: {} units", built.units);
    assert!(built.units > 2 * RECEIPTS, "the activation builds the indexes one receipt a unit");
    println!("    the reorganisation, seq {reorganisation}: {} units", stepped[&reorganisation].units);

    println!("==> 6. engine replay --micro-steps --witness proves every unit after the activation from its witness");
    let (mut proved, mut refused) = (0, 0);
    micro_steps::witness::replay(&node.dir, |witnessed| {
        if witnessed.seq > activation {
            (proved, refused) = (proved + witnessed.proved, refused + witnessed.custody + witnessed.activation);
        }
    })
    .expect("every unit replays from its witness");
    println!("    after the activation: {proved} units from witnesses, {refused} refused");
    assert!(proved > 0 && refused == 0, "{proved} units proved and {refused} refused after the activation");

    println!("==> 7. a restart and a whole replay reach the same root");
    let restarted = super::levels_scenario::restart(&mut node, &genesis).await;
    let mut whole = replay(&node.entries()).expect("the log replays").engine;
    assert_eq!(whole.state_root(), restarted);
    println!("PASS: the indexes build one receipt a unit, and custody commands read only their own receipts");
}

/// A receipt for `beneficiary` at vault id `id` in `block`, from the transaction whose hash starts with `id`'s bytes
/// and ends with `tx`, its block hash `fork`, made odd, repeated.
fn receipt(id: u64, block: u64, fork: u8, beneficiary: AccountId, tx: u64) -> DepositReceipt {
    // A marker byte keeps the transaction hash, and the block hash, from being zero, which a receipt never is.
    let mut hash = [0u8; 32];
    hash[..8].copy_from_slice(&id.to_be_bytes());
    hash[8] = 0xee;
    hash[24..].copy_from_slice(&tx.to_be_bytes());
    DepositReceipt {
        block,
        block_hash: B256::repeat_byte(fork | 0x01),
        tx_hash: B256::from(hash),
        log_index: 0,
        transaction_deposit_index: 0,
        deposit_id: id,
        beneficiary: DepositBeneficiary::Trader { account: beneficiary },
        amount: Fixed::from_int(10),
        event: None,
    }
}

/// Sequences the custody watcher's screened credit of `receipt`, funded by `payer`, which must apply; returns its seq.
async fn screened_credit(node: &Node, receipt: &DepositReceipt, payer: AccountId) -> u64 {
    let receipt = receipt.clone();
    let cmd = node
        .state
        .query(move |engine| {
            let deposit = engine_core::access::receipt_access_deposit(&receipt, Some(payer));
            let hash = eip712::deposit_screening_hash(&deposit);
            let evidence = crate::test_support::access::proof(engine, hash, deposit.account, deposit.payer);
            Command::AccessCustodyDeposit { receipt, payer: Some(payer), evidence }
        })
        .await
        .unwrap();
    submitted(node, cmd).await
}

/// Sequences `cmd`, of which nothing may be refused; returns its seq.
async fn submitted(node: &Node, cmd: Command) -> u64 {
    let events = node.state.submit(cmd).await.unwrap();
    let refused =
        events.iter().any(|event| matches!(event, Event::CustodyDepositRejected { .. } | Event::AdminRejected { .. }));
    assert!(!refused, "{events:?}");
    node.state.query(|engine| engine.last_seq().expect("a command applied")).await.unwrap()
}

/// The revision `receipt` was last changed at.
async fn revision(node: &Node, receipt: &DepositReceipt) -> u64 {
    let reference = receipt.reference();
    node.state.query(move |engine| engine.recorded_deposit(&reference).expect("recorded").updated_at_seq).await.unwrap()
}

/// The seq of the first logged command `matches` names.
fn seq_where(node: &Node, matches: impl Fn(&Command) -> bool) -> u64 {
    commands(node).iter().find(|command| matches(&command.sequenced.cmd)).expect("the command is logged").sequenced.seq
}

/// The commands the node's log holds.
fn commands(node: &Node) -> Vec<CommandEntry> {
    node.entries()
        .into_iter()
        .filter_map(|entry| match entry {
            LogEntry::Command(command) => Some(command),
            _ => None,
        })
        .collect()
}

/// Every read the command at `seq` makes, its units run on a fresh replay of the commands before it.
fn reads_of(commands: &[CommandEntry], seq: u64) -> Vec<Read> {
    let mut engine = Engine::new();
    commands
        .iter()
        .map(|entry| &entry.sequenced)
        .take_while(|sequenced| sequenced.seq < seq)
        .for_each(|sequenced: &Sequenced| drop(engine.apply(sequenced).expect("the log applies")));
    let command = commands.iter().find(|entry| entry.sequenced.seq == seq).expect("the command");
    let (input, chunked) = micro_steps::input_of(command).expect("its input");
    let mut continuation = Continuation::init(seq, command.sequenced.ts, input.commitment(), chunked);
    let mut reads = Vec::new();
    while continuation.halted().is_none() {
        let report;
        (continuation, report) = engine.step(continuation, &input).expect("a unit runs");
        reads.extend(report.reads.reads);
    }
    reads
}

/// Asserts `reads` read no receipt set whole, by length or iteration, and no receipt but those of the transaction
/// `own` names; returns how many receipts it read by key, and how many reads of receipt sets it made.
fn own_reads(reads: &[Read], own: &str, name: &str) -> (usize, usize) {
    let mut keys = 0;
    let mut receipts = 0;
    for read in reads.iter().filter(|read| RECEIPT_SETS.contains(&read.collection)) {
        receipts += 1;
        assert!(!matches!(read.mode, ReadMode::Iteration | ReadMode::Len), "the {name}: {read:?}");
        if read.collection == "deposits" && read.mode == ReadMode::Key {
            let key = read.key.as_deref().expect("a key read names its key");
            assert!(key.contains(own), "the {name} read another receipt: {key}");
            keys += 1;
        }
    }
    (keys, receipts)
}

/// Restarts the node's sequencer from its log, as a new release's boot does, activating the latest version.
async fn restart_onto_latest(node: &mut Node, genesis: &Genesis) {
    let policy = node.state.query(|engine| engine.access_policy().cloned()).await.unwrap();
    let sequencer = node.tasks.remove(1);
    sequencer.abort();
    let _ = sequencer.await;
    let (operator, clock, dir) = (node.state.operator, node.clock.clone(), node.dir.clone());
    let (published, manifest) = watch::channel(Manifest::default());
    let cfg = crate::sequencer::SequencerConfig {
        access_policy: policy,
        chain_id: 31_337,
        vault: VAULT,
        operator,
        clock: clock.clone(),
        genesis: crate::sequencer::genesis_commands(genesis),
        ..sequencer_config(&dir, published)
    };
    let enclave = Arc::new(EnclaveKey::test_key());
    let mut recovered =
        Sequencer::recover(cfg, enclave, node.state.stream.clone(), mpsc::unbounded_channel().0).unwrap();
    recovered.activate_protocol().unwrap();
    recovered.trust(sample_around(clock.as_ref())).unwrap();
    let (tx, rx) = mpsc::channel(64);
    node.tasks.push(tokio::spawn(async move { recovered.run(rx).await.unwrap() }));
    (node.state.tx, node.state.manifest) = (tx, manifest);
    node.app = router(node.state.clone()).layer(Extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 9)))));
}
