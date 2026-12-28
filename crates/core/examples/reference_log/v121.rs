//! The session's `V121` part: input counters. A vote activates the version. The custody watcher finalises every receipt
//! the session left pending and the vault's frontier passes them all, and the staking mirror completes a scan past
//! every event it mirrored, one stamped after its command refused first; the node records the counters it read there,
//! the vault's at the frontier's deposit count. A stake and a proven fault count as they apply, a passed proposal as
//! the vote's rules refuse it, and an election and a rotation set the registry and the schedule could not emit now
//! count though refused on their merits; a stake naming the index after the next is refused, consuming nothing. A
//! client's deposit carries the vault's event, a credit without one is refused, and the frontier that passes its id
//! extends the vault's counter. The client rests a one-cancels-other pair far from the price, and the session ends as
//! the `V116` part's does.

use std::collections::BTreeMap;

use engine_core::access::receipt_access_deposit;
use engine_core::command::{AdminCommand, Command};
use engine_core::deposits::{
    CustodyCheckpoint, DepositBeneficiary, DepositReceipt, DepositReject, DepositUpdate, RecordedDeposit,
};
use engine_core::eip712::{self, B256};
use engine_core::election::RegistryElection;
use engine_core::emissions::TokenUnits;
use engine_core::event::Event;
use engine_core::governance::{PassedProposal, command_hash};
use engine_core::inputs::vault_record;
use engine_core::inputs::{InputCounter, InputCounters, InputCountersInit, InputSource, MirroredInput, ReceiptEvent};
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::operator_faults::ProvenFault;
use engine_core::protocol::ProtocolVersion;
use engine_core::turns::RegistryRotationSet;
use engine_core::types::{AccountId, Side};

use crate::common::close_spread::{attest, evidence};
use crate::common::oco::{accepted, limit, oco, stop};
use crate::common::{BTC, Client, Harness, f};
use crate::v81::{applied, mark, scheduled};
use crate::v109::settle;
use crate::v112::{WINDOWS, resume};

/// This part's proposal ids: the activation, and the refused proposal its vote mirrors.
const PROPOSAL: u64 = 1_210;
/// The seed of the key this part deposits through.
const CLIENT_SEED: u8 = 0x17;
/// The account this part stakes for and proves a fault of.
const MEMBER: AccountId = AccountId([0x17; 20]);
/// The blocks this part's frontiers and mirrors name are marked with this byte.
const MARK: u8 = 0x17;
/// An hour, in milliseconds.
const HOUR_MS: i64 = 3_600_000;

/// Activates `V121` by vote, records the counters, mirrors an event of each source, counts a deposit, then ends as
/// the `V116` part does.
pub(crate) fn session(h: &mut Harness) {
    // The `V120` part, which runs right before, ends in the window of a rollback, which runs out and reopens BTC.
    h.advance(WINDOWS.rollback_ms);
    let start = mark(h, BTC);
    h.price(BTC, &start.to_string());
    settle(h);
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V121 };
    scheduled(h, PROPOSAL, &activation);
    h.advance(NOTICE_MS);
    settle(h);
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V121);
    settle(h);

    let deposits = settle_custody(h);
    let block = complete_scan(h);
    let read = |count: u64, byte: u8| Some(InputCounter { count, hash: B256::repeat_byte(byte) });
    let counters = InputCounters {
        vault: read(deposits, 0x01),
        staking: read(57, 0x02),
        registry: read(23, 0x03),
        schedule: read(41, 0x04),
        vote: read(9, 0x05),
        fault_proof: read(2, 0x06),
    };
    let init = InputCountersInit { block, block_hash: B256::repeat_byte(MARK), counters: counters.clone() };
    h.admin(AdminCommand::InitInputCounters(init));
    assert_eq!(h.engine.input_counters(), Some(&counters));
    mirrors(h, block);
    let client = deposit(h, deposits);

    // The session ends holding a one-cancels-other pair far from the price, contracts of the next binary ladders and in
    // a rollback's window, as the `V116` part's does, so the latest version's states hold every record the root binds
    // (`tests/root_coverage.rs`).
    let start = mark(h, BTC);
    h.price(BTC, &start.to_string());
    let (above, below) = (start.mul_bps(13_000).to_string(), start.mul_bps(7_000).to_string());
    let pair = [stop(1, BTC, Side::Buy, "0.001", &above), limit(2, BTC, Side::Buy, "0.001", &below)];
    assert_eq!(accepted(&oco(h, &client, pair)).len(), 2);
    let client = Client { expires_at: h.ts + 60_000, ..Client::new(crate::v109::CLIENT_SEED) };
    crate::v109::hold_next_daily(h, &client, start);
    resume(h);
    crate::v93::freeze(h);
}

/// Finalises every receipt the session left pending, then moves the custody frontier past every receipt: the
/// deposit count it reaches.
fn settle_custody(h: &mut Harness) -> u64 {
    for recorded in h.engine.unfinalised_deposit_records(0, u64::MAX - 1) {
        let update = DepositUpdate::Finalise { receipt: recorded.receipt, observed_at_seq: recorded.updated_at_seq };
        let events = h.cmd(Command::CustodyDeposit(Box::new(update)));
        assert!(!events.iter().any(|event| matches!(event, Event::CustodyDepositRejected { .. })), "{events:?}");
    }
    let encoded = serde_json::to_value(&h.engine).expect("the engine encodes");
    let deposits: BTreeMap<String, RecordedDeposit> =
        serde_json::from_value(encoded["deposits"].clone()).expect("the receipts decode");
    let old = h.engine.custody_checkpoint().expect("the session's frontier");
    let block = deposits.values().map(|recorded| recorded.receipt.block).fold(old.block, u64::max) + 1;
    let count = deposits.values().map(|recorded| recorded.receipt.deposit_id + 1).fold(old.deposit_count, u64::max);
    let frontier = CustodyCheckpoint { block, block_hash: B256::repeat_byte(MARK), deposit_count: count };
    let events = h.cmd(Command::CustodyFinalised(frontier));
    assert!(events.is_empty(), "{events:?}");
    count
}

/// The staking mirror completes a scan past every event it mirrored: its block. A scan stamped after its command is
/// refused first. The scan that completes names the block time it had reached, so it releases none of the staking
/// epochs the session holds.
fn complete_scan(h: &mut Harness) -> u64 {
    let staking = h.engine.staking().expect("the session staked");
    let completed = staking.completed_through.map_or(0, |completed| completed.block);
    let reached = staking.completed_through.and_then(|completed| completed.time);
    let block = staking.mirrored_through.unwrap_or(0).max(completed) + 1;
    let scan = |block_time| Command::StakingProgress {
        block,
        block_hash: B256::repeat_byte(MARK),
        block_time,
        named_turn: None,
    };
    let events = h.cmd(scan(Some(h.ts + HOUR_MS)));
    let late = |event: &Event| match event {
        Event::AdminRejected { reason } => reason.contains("after the command's stamp"),
        _ => false,
    };
    assert!(matches!(&events[..], [event] if late(event)), "{events:?}");
    let events = h.cmd(scan(reached));
    assert!(!events.iter().any(|event| matches!(event, Event::AdminRejected { .. })), "{events:?}");
    block
}

/// One mirrored event of each chain source after `block`, each at the next index, and a stake naming another.
fn mirrors(h: &mut Harness, block: u64) {
    let time = (h.ts / 1_000) as u64;
    let next = |h: &Harness, source: InputSource, ahead: u64| {
        let counter = h.engine.input_counters().and_then(|counters| counters.get(source)).expect("counted");
        Some(MirroredInput { index: counter.count + ahead, time })
    };
    let stake = |h: &Harness, ahead: u64| Command::Stake {
        account: MEMBER,
        amount: TokenUnits(1_000),
        block: block + 1,
        chain_ref: format!("0xstake:117:{}", h.log.len()),
        input: next(h, InputSource::Staking, ahead),
    };
    let events = h.cmd(stake(h, 1));
    assert_eq!(events, [Event::Staked { account: MEMBER, amount: TokenUnits(1_000) }]);
    let events = h.cmd(stake(h, 2));
    assert!(matches!(&events[..], [Event::MirroredInputRefused { source: InputSource::Staking, .. }]), "{events:?}");

    let election = RegistryElection {
        epoch: 1_170,
        candidate: MEMBER,
        admin_key: AccountId([0x18; 20]),
        admin_pq_key_id: Some(B256::repeat_byte(0x19)),
        effective_at: (h.ts / 1_000 + NOTICE_MS / 1_000) * 1_000,
        block: block + 2,
        chain_ref: "0xelect:117".into(),
        release: Some(B256::repeat_byte(0x1a)),
        input: next(h, InputSource::Registry, 1),
    };
    let events = h.cmd(Command::ElectOperator(election));
    assert!(matches!(&events[..], [Event::ElectionRejected { .. }]), "{events:?}");

    let first = *h.engine.daily_turns().sets.keys().next().expect("the session's schedule adopted sets");
    let adoption = RegistryRotationSet {
        set: first,
        epoch: 1_170,
        effective_at: (h.ts / 1_000) * 1_000,
        quorum: true,
        members: Vec::new(),
        block: block + 3,
        chain_ref: "0xset:117".into(),
        input: next(h, InputSource::Schedule, 1),
    };
    let events = h.cmd(Command::AdoptRotationSet(adoption));
    assert!(matches!(&events[..], [Event::ElectionRejected { .. }]), "{events:?}");

    let command = AdminCommand::SetReduceOnly { market: None, reduce_only: true };
    let passed = PassedProposal {
        proposal: PROPOSAL + 1,
        fast: false,
        command_hash: command_hash(&command),
        command: Some(command),
        block: block + 4,
        chain_ref: "0xvote:117".into(),
        set: Some(first),
        yes_weight: Some(TokenUnits(70)),
        total_weight: Some(TokenUnits(100)),
        command_bytes: None,
        input: next(h, InputSource::Vote, 1),
    };
    let events = h.cmd(Command::PassProposal(Box::new(passed)));
    assert!(matches!(&events[..], [Event::ProposalRefused { .. }]), "{events:?}");

    let fault = ProvenFault {
        member: MEMBER,
        turn: 20_800,
        position: 1,
        signer_epoch: 3,
        seq: h.log.len() as u64,
        block: block + 5,
        chain_ref: "0xfault:117".into(),
        input: next(h, InputSource::FaultProof, 1),
    };
    let events = h.cmd(Command::ProveFault(fault));
    assert!(matches!(&events[..], [Event::OperatorFaultProven { .. }]), "{events:?}");
    let counts = InputSource::ALL.map(|source| h.engine.input_counters().and_then(|c| c.get(source)).map(|c| c.count));
    assert_eq!(counts[1..], [Some(58), Some(24), Some(42), Some(10), Some(3)]);
}

/// A client's deposit at vault id `id`, the next the vault counts: a credit without the vault's event is refused, and
/// one with it is finalised and counted as the frontier passes it. Returns the client.
fn deposit(h: &mut Harness, id: u64) -> Client {
    let client = Client { expires_at: h.ts + 60_000, ..Client::new(CLIENT_SEED) };
    attest(h, &client);
    let old = h.engine.custody_checkpoint().expect("the session's frontier");
    let receipt = DepositReceipt {
        block: old.block + 1,
        block_hash: B256::repeat_byte(MARK + 1),
        tx_hash: B256::repeat_byte(MARK + 2),
        log_index: 0,
        transaction_deposit_index: 0,
        deposit_id: id,
        beneficiary: DepositBeneficiary::Trader { account: client.account },
        amount: f("1000"),
        event: Some(ReceiptEvent { time: (h.ts / 1_000) as u64, from: Some(client.account) }),
    };
    let unrecorded = DepositReceipt { event: None, ..receipt.clone() };
    let events = h.cmd(credit(h, &unrecorded, &client));
    let refused = Event::CustodyDepositRejected { receipt: unrecorded, reason: DepositReject::InvalidReceiptEvent };
    assert_eq!(events, [refused]);
    let events = h.cmd(credit(h, &receipt, &client));
    assert!(events.iter().any(|event| matches!(event, Event::CustodyDepositChanged { .. })), "{events:?}");
    let observed_at_seq = h.engine.recorded_deposit(&receipt.reference()).expect("credited").updated_at_seq;
    let finalise = DepositUpdate::Finalise { receipt: receipt.clone(), observed_at_seq };
    h.cmd(Command::CustodyDeposit(Box::new(finalise)));
    let before = h.engine.input_counters().and_then(|counters| counters.vault).expect("the vault is counted");
    let frontier = CustodyCheckpoint { block: receipt.block, block_hash: receipt.block_hash, deposit_count: id + 1 };
    assert!(h.cmd(Command::CustodyFinalised(frontier)).is_empty());
    let after = h.engine.input_counters().and_then(|counters| counters.vault);
    assert_eq!(after, before.chain(&vault_record(&receipt).expect("a counted receipt").as_record()));
    client
}

/// The custody watcher's screened credit of `receipt`, paid by the client.
fn credit(h: &Harness, receipt: &DepositReceipt, client: &Client) -> Command {
    let deposit = receipt_access_deposit(receipt, Some(client.account));
    let evidence = evidence(h, eip712::deposit_screening_hash(&deposit), deposit.account, deposit.payer);
    Command::AccessCustodyDeposit { receipt: receipt.clone(), payer: Some(client.account), evidence }
}
