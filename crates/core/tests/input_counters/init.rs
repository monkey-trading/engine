//! The node's `InitInputCounters`: from `V121`, once, the node's alone, and only where its counts line up with what the
//! log has consumed.

use alloy_primitives::B256;
use engine_core::command::{AdminCommand, Command};
use engine_core::deposits::{CustodyCheckpoint, DepositUpdate};
use engine_core::event::Event;
use engine_core::governance::{PassedProposal, command_hash};
use engine_core::inputs::{InputCounter, InputCounters, InputCountersInit};
use engine_core::protocol::ProtocolVersion;

use crate::common::acct;
use crate::support::{FRONTIER, adopt, block_hash, every, harness, init, init_at, progress, stake, switch, unscanned};
use crate::vault::receipt;

/// The rejection among `events`.
fn rejection(events: &[Event]) -> &str {
    match events {
        [Event::AdminRejected { reason }] => reason,
        _ => panic!("{events:?}"),
    }
}

/// Only the staking contract counted, at `counter`.
fn staking_at(counter: InputCounter) -> InputCounters {
    InputCounters { staking: Some(counter), ..InputCounters::default() }
}

fn hashed(count: u64) -> InputCounter {
    InputCounter { count, hash: B256::repeat_byte(0x99) }
}

#[test]
fn the_counters_need_v121_and_are_recorded_once() {
    let mut h = unscanned(ProtocolVersion::V116);
    progress(&mut h, FRONTIER);
    let zero = every(InputCounter::default());
    assert_eq!(rejection(&init(&mut h, zero.clone())), "input counters need protocol V121");
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V121 });
    assert_eq!(init(&mut h, zero.clone()), [Event::AdminApplied]);
    assert_eq!(h.engine.input_counters(), Some(&zero));
    assert_eq!(rejection(&init(&mut h, zero.clone())), "the input counters are already recorded");
}

#[test]
fn only_the_node_records_the_counters() {
    let mut h = harness();
    let counters = every(InputCounter::default());
    let init = InputCountersInit { block: FRONTIER, block_hash: block_hash(FRONTIER), counters };
    let command = AdminCommand::InitInputCounters(init);
    assert_eq!(rejection(&h.operate(command.clone())), "the operator may not send this command");
    // A set in effect and rotation on: votes govern, and still carry no counters.
    let cmd = adopt(&h, 1, None);
    h.cmd(cmd);
    let cmd = switch(&h, true, None);
    h.cmd(cmd);
    let passed = PassedProposal {
        proposal: 7,
        fast: false,
        command_hash: command_hash(&command),
        command: Some(command),
        block: FRONTIER + 100,
        chain_ref: "0xvote:7".into(),
        set: None,
        yes_weight: None,
        total_weight: None,
        command_bytes: None,
        input: None,
    };
    let events = h.cmd(Command::PassProposal(Box::new(passed)));
    assert!(
        matches!(&events[..], [Event::ProposalRefused { reason, .. }] if reason.starts_with("a normal vote changes only")),
        "{events:?}"
    );
    assert_eq!(h.engine.input_counters(), None);
}

#[test]
fn a_block_past_the_scan_frontier_is_refused() {
    let mut h = harness();
    let counters = staking_at(InputCounter::default());
    let events = init_at(&mut h, FRONTIER + 1, block_hash(FRONTIER + 1), counters.clone());
    assert_eq!(rejection(&events), "block 11 is past the scan frontier at block 10");
    let other = B256::repeat_byte(0x42);
    let events = init_at(&mut h, FRONTIER, other, counters.clone());
    assert_eq!(rejection(&events), format!("block 10 is {other}, not the scan frontier's {}", block_hash(FRONTIER)));
    assert_eq!(
        rejection(&init_at(&mut h, FRONTIER, B256::ZERO, counters.clone())),
        "the counters' block hash is nonzero"
    );
    // The vault alone reads its count at the custody frontier, whatever the block.
    let vault = InputCounters { vault: Some(InputCounter::default()), ..InputCounters::default() };
    assert_eq!(init_at(&mut h, FRONTIER + 1, block_hash(FRONTIER + 1), vault), [Event::AdminApplied]);
}

#[test]
fn a_count_below_the_events_the_log_consumed_is_refused() {
    let mut h = harness();
    // A stake the log mirrors at block 50 before any counter, then a scan through 60.
    let mut cmd = stake(&h, acct(1), 10, None);
    if let Command::Stake { block, .. } = &mut cmd {
        *block = 50;
    }
    h.cmd(cmd);
    progress(&mut h, 60);
    let events = init_at(&mut h, 40, block_hash(40), staking_at(hashed(1)));
    assert_eq!(rejection(&events), "block 40 is before the last mirrored event's block 50");
    let events = init_at(&mut h, 55, block_hash(55), staking_at(hashed(1)));
    assert_eq!(events, [Event::AdminApplied]);
}

#[test]
fn a_vault_count_other_than_the_finalised_deposit_count_is_refused() {
    let mut h = harness();
    let frontier = CustodyCheckpoint { block: 5, block_hash: B256::repeat_byte(5), deposit_count: 3 };
    assert!(h.cmd(Command::CustodyFinalised(frontier)).is_empty());
    let vault = |count| InputCounters { vault: Some(hashed(count)), ..InputCounters::default() };
    assert_eq!(rejection(&init(&mut h, vault(2))), "the vault's count 2 is not the finalised deposit count 3");
    assert_eq!(rejection(&init(&mut h, vault(4))), "the vault's count 4 is not the finalised deposit count 3");
    assert_eq!(init(&mut h, vault(3)), [Event::AdminApplied]);
}

#[test]
fn with_no_scan_frontier_every_chain_count_starts_at_zero() {
    let mut h = unscanned(ProtocolVersion::LATEST);
    let events = init(&mut h, staking_at(hashed(1)));
    assert_eq!(rejection(&events), "with no scan frontier completed, every chain count starts at zero");
    assert_eq!(init(&mut h, every(InputCounter::default())), [Event::AdminApplied]);
}

#[test]
fn a_counter_hashes_zero_exactly_while_it_counts_nothing() {
    let mut h = harness();
    let reason = "a counter's hash is zero exactly while its count is";
    assert_eq!(rejection(&init(&mut h, staking_at(hashed(0)))), reason);
    let unhashed = InputCounter { count: 1, hash: B256::ZERO };
    assert_eq!(rejection(&init(&mut h, staking_at(unhashed))), reason);
    assert_eq!(init(&mut h, staking_at(hashed(1))), [Event::AdminApplied]);
}

#[test]
fn a_count_that_cannot_advance_is_refused() {
    let mut h = harness();
    let reason = format!("a counter at {} cannot advance", u64::MAX);
    assert_eq!(rejection(&init(&mut h, staking_at(hashed(u64::MAX)))), reason);
    assert_eq!(init(&mut h, staking_at(hashed(u64::MAX - 1))), [Event::AdminApplied]);
}

#[test]
fn a_receipt_above_the_frontier_without_its_event_holds_the_vault_count() {
    let mut h = harness();
    let unrecorded = receipt(0, None);
    let events = h.cmd(Command::CustodyDeposit(Box::new(DepositUpdate::Credit { receipt: unrecorded.clone() })));
    assert!(events.iter().any(|event| matches!(event, Event::CustodyDepositChanged { .. })), "{events:?}");
    let vault = InputCounters { vault: Some(InputCounter::default()), ..InputCounters::default() };
    let reason = format!("receipt {} above the finalised frontier carries no event to count", unrecorded.reference());
    assert_eq!(rejection(&init(&mut h, vault)), reason);
    assert_eq!(init(&mut h, every(InputCounter::default())), [Event::AdminRejected { reason }]);
    assert_eq!(init(&mut h, staking_at(InputCounter::default())), [Event::AdminApplied]);
}
