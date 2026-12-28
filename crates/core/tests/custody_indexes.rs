//! From `V119` the custody indexes a command reads are committed in the state tree, through `Engine::apply` and
//! `Engine::step`: the activation builds them from 5,000 receipts above the finalised frontier one item a unit, whole
//! and unit by unit to the same root, and to the coverage and exit terms the derived indexes gave; a credit, a reversal
//! and a replacement then read only their own receipts, by the read tracker's record; the exit terms follow every
//! custody command as the derived indexes' do, and an engine decoded from its encoding computes the same roots. Every
//! unit's reads of the missing runs stay bounded (`bounds`), an activation that also splits `V118`'s snapshots builds
//! the indexes after them (`snapshots`), and a witness binds the indexes (`witness`).

#[path = "custody_indexes/bounds.rs"]
mod bounds;
mod common;
#[allow(dead_code)]
#[path = "corporate_snapshots/support.rs"]
mod corporate;
#[allow(dead_code)]
#[path = "deposit_reorganisation/support.rs"]
mod reorg;
#[path = "custody_indexes/snapshots.rs"]
mod snapshots;
#[allow(dead_code)]
#[path = "staking/support.rs"]
mod support;
#[path = "custody_indexes/witness.rs"]
mod witness;

use std::collections::BTreeSet;

use alloy_primitives::B256;
use common::micro::step_through;
use common::{Client, Harness, f};
use engine_core::Engine;
use engine_core::command::{AdminCommand, Command, Sequenced};
use engine_core::deposits::{
    CustodyCheckpoint, DepositBeneficiary, DepositReceipt, DepositReject, DepositUpdate, LegacyDeposit,
};
use engine_core::event::Event;
use engine_core::machine::{CommandInput, Continuation, Phase, Read, ReadMode};
use engine_core::merkle::ExitTerms;
use engine_core::protocol::ProtocolVersion;
use reorg::{credit, moved, receipt, rejected, reorganise, replace, revision};

/// The receipts above the finalised frontier the populated cases hold.
const RECEIPTS: u64 = 5_000;
/// The block of the frontier the populated cases advance to, below every receipt's.
const FRONTIER_BLOCK: u64 = 900;
/// The most reads of the missing runs and their principals one unit of the build or of a credit after it makes.
const MAX_RUN_READS: usize = 12;

#[test]
fn the_activation_builds_the_indexes_over_5000_receipts_one_a_unit() {
    let mut h = populated(ProtocolVersion::V118);
    let (coverage, pending) = (h.engine.custody_deposit_coverage(), h.engine.unfinalised_deposits(0, u64::MAX));
    let terms = terms(&mut h.engine);
    assert_eq!(coverage, Some(1 + RECEIPTS), "the frontier's count and every live receipt above it");
    let activation = activate(&h, ProtocolVersion::V119);
    let mut stepped = decoded(&h.engine);
    let whole = h.engine.apply(&activation).expect("in sequence");
    let units = step_through(&mut stepped, &activation, None, false, true);
    assert_eq!(units.events, whole);
    assert_eq!(stepped.state_root(), h.engine.state_root(), "unit by unit, from rebuilt transients, to the same root");
    // Each receipt twice, the activation's own unit and the input, begin and halt units around them.
    let early = units.phases.iter().filter(|phase| **phase == Phase::Early).count() as u64;
    // The frontier's receipt, every receipt above it and every ninth again in a later block.
    let receipts = 1 + RECEIPTS + RECEIPTS / 9;
    assert!(early >= 2 * receipts, "{early} early units for {receipts} receipts");
    assert_eq!(h.engine.custody_deposit_coverage(), coverage);
    assert_eq!(h.engine.unfinalised_deposits(0, u64::MAX), pending);
    assert_eq!(self::terms(&mut h.engine), terms, "the committed coverage gives the derived one's terms");
}

/// One activation from `V113` runs `V114`'s relayout and `V116`'s count walk, then builds the custody indexes, each one a
/// unit, whole and unit by unit to the same root, and to the coverage and exit terms the derived indexes gave.
#[test]
fn an_activation_across_v114_and_v116_runs_their_walks_then_builds_the_indexes() {
    let mut h = populated(ProtocolVersion::V113);
    let (coverage, terms) = (h.engine.custody_deposit_coverage(), terms(&mut h.engine));
    let early = |reads: &[(Phase, Vec<Read>)]| -> Vec<bool> {
        let takes_receipt =
            |reads: &Vec<Read>| reads.iter().any(|r| r.collection == "deposits" && r.mode == ReadMode::Key);
        reads.iter().filter(|(phase, _)| *phase == Phase::Early).map(|(_, reads)| takes_receipt(reads)).collect()
    };
    // `V116`'s activation alone: its own unit, then one a moved entry and one an account's count leaf.
    let alone = early(&unit_reads(&mut decoded(&h.engine), &activate(&h, ProtocolVersion::V116)));
    assert!(alone.len() > 2 && !alone.contains(&true), "the book holds collections to move: {alone:?}");
    let activation = activate(&h, ProtocolVersion::V119);
    let units = early(&unit_reads(&mut decoded(&h.engine), &activation));
    // The same units run the earlier walks, and each later one takes a receipt, one walk over them and then another.
    assert_eq!(units[..alone.len()], alone[..]);
    let receipts = 1 + RECEIPTS + RECEIPTS / 9;
    assert!(units[alone.len()..].iter().filter(|takes| **takes).count() as u64 >= 2 * receipts);
    let mut stepped = decoded(&h.engine);
    let whole = h.engine.apply(&activation).expect("in sequence");
    let units = step_through(&mut stepped, &activation, None, false, true);
    assert_eq!(units.events, whole);
    assert_eq!(stepped.state_root(), h.engine.state_root(), "unit by unit, from rebuilt transients, to the same root");
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V119);
    assert_eq!(h.engine.custody_deposit_coverage(), coverage);
    assert_eq!(self::terms(&mut h.engine), terms, "the committed coverage gives the derived one's terms");
}

#[test]
fn a_build_unit_reads_its_item_and_the_next() {
    let mut h = populated(ProtocolVersion::V118);
    let activation = activate(&h, ProtocolVersion::V119);
    let reads = unit_reads(&mut h.engine, &activation);
    let builds: Vec<&Vec<Read>> =
        reads.iter().filter(|(phase, _)| *phase == Phase::Early).map(|(_, reads)| reads).skip(1).collect();
    assert!(builds.len() as u64 >= 2 * RECEIPTS);
    for reads in builds {
        let keys: BTreeSet<&str> = reads
            .iter()
            .filter(|read| read.collection == "deposits" && read.mode == ReadMode::Key)
            .filter_map(|read| read.key.as_deref())
            .collect();
        assert!(keys.len() <= 1, "a build unit takes one receipt: {reads:?}");
        // It seeks its item and the next, across a walk's end into each later walk's start, each seek reading one entry:
        // at most four seeks, at the last receipt of the second walk.
        let walks: Vec<&Read> = reads
            .iter()
            .filter(|read| read.mode == ReadMode::Iteration)
            .filter(|read| ["deposits", "legacy_deposits", "withdrawal_queue"].contains(&read.collection))
            .collect();
        assert!(walks.len() <= 4 && walks.iter().all(|read| read.entries <= 1), "{reads:?}");
        // The last units name the exit terms' gaps one a unit, each with its principal: of the 200 runs below the highest
        // live id, no unit reads more than a few runs or principals.
        let runs = reads.iter().filter(|read| ["custody_missing", "custody_unheld"].contains(&read.collection)).count();
        assert!(runs <= MAX_RUN_READS, "{runs} reads of the missing runs and principals: {reads:?}");
    }
}

#[test]
fn a_credit_a_reversal_and_a_replacement_read_only_their_own_receipts() {
    let mut h = populated(ProtocolVersion::V119);
    let client = Client::new(0x71);
    common::close_spread::attest(&mut h, &client);
    let fresh = receipt(100_000, 20_000, 0x71, 0x72, client.account, "1000");
    let cmd = credit_cmd(&h, &fresh, client.account);
    reads_own(&mut h, "credit", cmd, &fresh);
    let observed_at_seq = revision(&h, &fresh);
    let reverse = DepositUpdate::Reverse { receipt: fresh.clone(), observed_at_seq };
    reads_own(&mut h, "reversal", Command::CustodyDeposit(Box::new(reverse)), &fresh);
    let again = DepositReceipt { block: fresh.block + 10, block_hash: B256::repeat_byte(0x73), ..fresh.clone() };
    assert_eq!(rejected(&credit(&mut h, &again, client.account)), None);
    let onward = moved(&again, again.deposit_id, 0x74);
    let cmd = replacement_cmd(&h, &again, &onward, client.account);
    reads_own(&mut h, "replacement", cmd, &fresh);
    assert_eq!(h.engine.recorded_deposit(&onward.reference()).map(|recorded| recorded.receipt.clone()), Some(onward));
}

#[test]
fn the_exit_terms_follow_custody_commands_as_the_derived_indexes_do() {
    let [mut derived, mut committed] = [ProtocolVersion::V118, ProtocolVersion::V119].map(support::harness);
    let scenario = |h: &mut Harness| -> Vec<ExitTerms> {
        let client = Client::new(0x61);
        common::close_spread::attest(h, &client);
        let mut terms = vec![];
        let at = |id: u64, block: u64, fork: u8| receipt(id, block, fork, 0x60 + id as u8, client.account, "100");
        let receipts: Vec<DepositReceipt> = [0, 1, 2, 5, 9].into_iter().map(|id| at(id, 1_000 + id, 0x10)).collect();
        for receipt in &receipts {
            assert_eq!(rejected(&credit(h, receipt, client.account)), None);
            terms.push(self::terms(&mut h.engine));
        }
        // A reversal leaves its id missing, a replacement moves a deposit to a higher id, a frontier covers the first.
        let observed_at_seq = revision(h, &receipts[1]);
        let reverse = DepositUpdate::Reverse { receipt: receipts[1].clone(), observed_at_seq };
        h.cmd(Command::CustodyDeposit(Box::new(reverse)));
        terms.push(self::terms(&mut h.engine));
        let onward = moved(&receipts[3], 12, 0x20);
        assert_eq!(rejected(&replace(h, &receipts[3], revision(h, &receipts[3]), &onward, client.account)), None);
        terms.push(self::terms(&mut h.engine));
        let observed_at_seq = revision(h, &receipts[0]);
        h.cmd(Command::CustodyDeposit(Box::new(DepositUpdate::Finalise {
            receipt: receipts[0].clone(),
            observed_at_seq,
        })));
        let block = receipts[0].block;
        h.cmd(Command::CustodyFinalised(CustodyCheckpoint {
            block,
            block_hash: B256::repeat_byte(0x10),
            deposit_count: 1,
        }));
        terms.push(self::terms(&mut h.engine));
        // A reorganisation moves two deposits up an id each; a command that changes no receipt carries the terms.
        let moves = reorg::moves(
            h,
            [
                (&receipts[2], &moved(&receipts[2], 3, 0x30), client.account),
                (&receipts[4], &moved(&receipts[4], 10, 0x30), client.account),
            ],
        );
        assert_eq!(rejected(&reorganise(h, moves)), None);
        terms.push(self::terms(&mut h.engine));
        h.cmd(Command::Tick);
        terms.push(self::terms(&mut h.engine));
        terms
    };
    let (from_derived, from_committed) = (scenario(&mut derived), scenario(&mut committed));
    assert_eq!(from_committed, from_derived);
    assert!(from_committed.iter().any(|terms| !terms.gaps.is_empty()), "the scenario leaves gaps: {from_committed:?}");
    let mut copy = decoded(&committed.engine);
    assert_eq!(copy.state_root(), committed.engine.state_root(), "a decoded engine's first root, every leaf hashed");
}

#[test]
fn a_credit_adopts_legacy_credits_by_their_transactions_count() {
    let run = |version: ProtocolVersion| {
        let mut h = Harness::v17();
        let account = common::acct(1);
        let shared = [legacy_receipt(0xa1, 0, 0, account), legacy_receipt(0xa1, 1, 1, account)];
        let lone = legacy_receipt(0xa2, 0, 2, account);
        let legacy_deposits = [&shared[0], &shared[1], &lone]
            .into_iter()
            .map(|receipt| {
                let chain_ref = format!("{}:{}", receipt.tx_hash, receipt.log_index);
                h.cmd(Command::Deposit { account, amount: receipt.amount, chain_ref: chain_ref.clone() });
                LegacyDeposit { chain_ref, beneficiary: receipt.beneficiary, amount: receipt.amount }
            })
            .collect();
        // Every market needs a close-spread ceiling before a version from `V40` activates.
        common::close_spread::install_expect(&mut h, common::close_spread::ceilings());
        h.admin(AdminCommand::ActivateCustodyFinality { version, legacy_deposits });
        let credit = |receipt: &DepositReceipt| {
            Command::CustodyDeposit(Box::new(DepositUpdate::Credit { receipt: receipt.clone() }))
        };
        // A receipt of the shared transaction at a log index no legacy credit names waits while its other credit does.
        let stray = legacy_receipt(0xa1, 5, 3, account);
        let cases = [credit(&shared[0]), credit(&stray), credit(&shared[1]), credit(&stray)];
        let mut events = Vec::new();
        let mut reads = Vec::new();
        for cmd in cases {
            let sequenced = Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd };
            reads.push(unit_reads(&mut decoded(&h.engine), &sequenced));
            events.push(h.engine.apply(&sequenced).expect("in sequence"));
            h.log.push(sequenced);
        }
        (events, reads)
    };
    let ((before, _), (after, reads)) = (run(ProtocolVersion::V118), run(ProtocolVersion::V119));
    assert_eq!(after, before, "the committed count refuses and adopts as the range read did");
    let refusals: Vec<Option<DepositReject>> = after.iter().map(|events| rejected(events)).collect();
    assert_eq!(refusals, [None, Some(DepositReject::ConflictingReceipt), None, None]);
    let stray: Vec<&Read> = reads[1].iter().flat_map(|(_, reads)| reads).collect();
    assert!(stray.iter().any(|read| read.collection == "custody_legacy" && read.mode == ReadMode::Key), "{stray:?}");
    assert!(!stray.iter().any(|read| read.collection == "legacy_deposits" && read.mode == ReadMode::Iteration));
}

#[test]
fn the_queue_approves_its_head_by_its_ticket() {
    let mut h = support::harness(ProtocolVersion::V119);
    let client = Client { expires_at: h.ts + 60_000, ..Client::new(0x81) };
    common::close_spread::attest(&mut h, &client);
    let deposit = receipt(0, 9_000, 0xa0, 0xb0, client.account, "1000");
    assert_eq!(rejected(&credit(&mut h, &deposit, client.account)), None);
    let observed_at_seq = revision(&h, &deposit);
    h.cmd(Command::CustodyDeposit(Box::new(DepositUpdate::Finalise { receipt: deposit, observed_at_seq })));
    let Command::Withdraw { account, amount, auth } =
        client.withdraw(h.engine.next_request_nonce(client.account), "100")
    else {
        unreachable!("a withdrawal")
    };
    let signed = auth.as_ref().expect("signed");
    let hash = engine_core::eip712::withdrawal_hash(&client.domain, account, amount, signed.nonce, signed.expires_at);
    let evidence = common::close_spread::evidence(&h, hash, Some(account), None);
    let request = engine_core::command::WithdrawalRequest { account, amount, auth };
    let cmd = Command::AccessWithdraw { request, evidence, payout_available: true };
    let sequenced = Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd };
    let reads: Vec<Read> = unit_reads(&mut decoded(&h.engine), &sequenced).into_iter().flat_map(|(_, r)| r).collect();
    let events = h.engine.apply(&sequenced).expect("in sequence");
    assert!(events.iter().any(|event| matches!(event, Event::WithdrawalApproved { .. })), "{events:?}");
    assert!(reads.iter().any(|read| read.collection == "custody_tickets" && read.mode == ReadMode::Key), "{reads:?}");
    assert!(!reads.iter().any(|read| read.collection == "withdrawal_queue" && read.mode == ReadMode::First));
}

// ── Helpers ──

/// A receipt for `account` of 100 USDC at vault id `id`, from the transaction whose hash is `tx` repeated, at
/// `log_index`, in a block past every other receipt's.
fn legacy_receipt(tx: u8, log_index: u64, id: u64, account: engine_core::types::AccountId) -> DepositReceipt {
    DepositReceipt {
        block: 30_000 + id,
        block_hash: B256::repeat_byte(0x31),
        tx_hash: B256::repeat_byte(tx),
        log_index,
        transaction_deposit_index: log_index,
        deposit_id: id,
        beneficiary: DepositBeneficiary::Trader { account },
        amount: f("100"),
        event: None,
    }
}

/// Access screening at `version` with 5,000 receipts above a finalised frontier at block 900 counting one deposit:
/// every fifth credited for a client, the rest pending a declaration, every ninth reversed again and every 25th id
/// passed over.
fn populated(version: ProtocolVersion) -> Harness {
    let mut h = support::harness(version);
    let client = Client::new(0x51);
    common::close_spread::attest(&mut h, &client);
    let settled = receipt(0, FRONTIER_BLOCK, 0x50, 0x50, client.account, "10");
    assert_eq!(rejected(&credit(&mut h, &settled, client.account)), None);
    let observed_at_seq = revision(&h, &settled);
    h.cmd(Command::CustodyDeposit(Box::new(DepositUpdate::Finalise { receipt: settled.clone(), observed_at_seq })));
    let frontier = CustodyCheckpoint { block: FRONTIER_BLOCK, block_hash: B256::repeat_byte(0x50), deposit_count: 1 };
    h.cmd(Command::CustodyFinalised(frontier));
    assert_eq!(h.engine.custody_checkpoint(), Some(frontier));
    let mut id: u64 = 1;
    for n in 0..RECEIPTS {
        id += if n % 25 == 24 { 2 } else { 1 };
        let mut tx = [0u8; 32];
        tx[..8].copy_from_slice(&id.to_be_bytes());
        let deposit = DepositReceipt {
            block: FRONTIER_BLOCK + 1 + n,
            block_hash: B256::repeat_byte(0x52),
            tx_hash: B256::from(tx),
            log_index: 0,
            transaction_deposit_index: 0,
            deposit_id: id,
            beneficiary: DepositBeneficiary::Trader { account: client.account },
            amount: f("10"),
            event: None,
        };
        let events = if n % 5 == 0 {
            credit(&mut h, &deposit, client.account)
        } else {
            h.cmd(Command::CustodyDeposit(Box::new(DepositUpdate::Credit { receipt: deposit.clone() })))
        };
        assert_eq!(rejected(&events), None, "{events:?}");
        if n % 9 == 8 {
            let observed_at_seq = revision(&h, &deposit);
            h.cmd(Command::CustodyDeposit(Box::new(DepositUpdate::Reverse {
                receipt: deposit.clone(),
                observed_at_seq,
            })));
            let again =
                DepositReceipt { block: deposit.block + RECEIPTS, block_hash: B256::repeat_byte(0x53), ..deposit };
            let events = h.cmd(Command::CustodyDeposit(Box::new(DepositUpdate::Credit { receipt: again })));
            assert_eq!(rejected(&events), None, "{events:?}");
        }
    }
    h
}

/// Applies `cmd` to `h`, asserting its units read no receipt collection whole, by length or iteration, and no
/// receipt but those of `own`'s transaction-local deposit.
/// The missing-id runs and their principal (`custody_missing`, `custody_unheld`) are walked by the exit terms' refresh:
/// only reversals and skipped ids add to them, and each frontier advance prunes them.
fn reads_own(h: &mut Harness, name: &str, cmd: Command, own: &DepositReceipt) {
    const RECEIPTS_READ: [&str; 11] = [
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
    let sequenced = Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd };
    let reads = unit_reads(&mut decoded(&h.engine), &sequenced);
    let events = h.engine.apply(&sequenced).expect("in sequence");
    assert_eq!(rejected(&events), None, "{name}: {events:?}");
    h.log.push(sequenced);
    let tx = format!("{}", own.tx_hash);
    for read in reads.iter().flat_map(|(_, reads)| reads) {
        if RECEIPTS_READ.contains(&read.collection) {
            assert!(!matches!(read.mode, ReadMode::Iteration | ReadMode::Len), "{name}: {read:?}");
        }
        if read.collection == "deposits" && read.mode == ReadMode::Key {
            let key = read.key.as_deref().expect("a key read names its key");
            assert!(key.contains(&tx), "{name} read another receipt: {key}");
        }
    }
}

/// The exit terms the next root commits.
fn terms(engine: &mut Engine) -> ExitTerms {
    engine.state_root();
    engine.exit_terms_proof().expect("a root under V38 or later").terms
}

/// `engine` decoded from its encoding, its derived indexes rebuilt.
fn decoded(engine: &Engine) -> Engine {
    let mut copy: Engine = serde_json::from_slice(&serde_json::to_vec(engine).unwrap()).unwrap();
    copy.rebuild_resting();
    copy.restore_indexes();
    copy
}

/// Applies `sequenced` to `engine` unit by unit, returning each unit's phase and reads.
fn unit_reads(engine: &mut Engine, sequenced: &Sequenced) -> Vec<(Phase, Vec<Read>)> {
    let input = CommandInput::new(sequenced.clone(), None);
    let mut continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), false);
    let mut units = Vec::new();
    while continuation.halted().is_none() {
        let report;
        (continuation, report) = engine.step(continuation, &input).expect("a unit runs");
        units.push((report.phase, report.reads.reads));
    }
    units
}

/// The watcher's screened credit of `receipt`, funded by `payer`.
fn credit_cmd(h: &Harness, receipt: &DepositReceipt, payer: engine_core::types::AccountId) -> Command {
    let deposit = engine_core::access::receipt_access_deposit(receipt, Some(payer));
    let hash = engine_core::eip712::deposit_screening_hash(&deposit);
    let evidence = common::close_spread::evidence(h, hash, deposit.account, deposit.payer);
    Command::AccessCustodyDeposit { receipt: receipt.clone(), payer: Some(payer), evidence }
}

/// The watcher's screened move of `orphan` to `replacement`, funded by `payer`.
fn replacement_cmd(
    h: &Harness,
    orphan: &DepositReceipt,
    replacement: &DepositReceipt,
    payer: engine_core::types::AccountId,
) -> Command {
    let deposit = engine_core::access::receipt_access_deposit(replacement, Some(payer));
    let hash = engine_core::eip712::deposit_screening_hash(&deposit);
    let evidence = common::close_spread::evidence(h, hash, deposit.account, deposit.payer);
    let update = DepositUpdate::Replace {
        receipt: orphan.clone(),
        observed_at_seq: revision(h, orphan),
        replacement: replacement.clone(),
        replacement_reversed_at_seq: None,
    };
    Command::AccessCustodyReplacement { update: Box::new(update), payer: Some(payer), evidence }
}

/// The activation of `version` as `h`'s next command.
fn activate(h: &Harness, version: ProtocolVersion) -> Sequenced {
    Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: Command::Admin(AdminCommand::ActivateProtocol { version }) }
}
