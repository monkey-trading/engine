//! Only the next index applies: a gap, a repeat or another order changes nothing, nor does a record the command cannot
//! rebuild, while a command refused on its merits consumes its event and a repeated reference consumes none. A source
//! the log does not count ignores the input a command names.

use alloy_primitives::{B256, Bytes};
use engine_core::command::Command;
use engine_core::emissions::TokenUnits;
use engine_core::event::{Event, Reject};
use engine_core::inputs::{InputCounter, InputCounters, InputSource};
use engine_core::types::AccountId;

use crate::common::acct;
use crate::support::{
    FRONTIER, assign, at, block, block_hash, counted, counted_harness, counter, elect, fault, harness, init_at, pass,
    progress, refused, slash, stake, switch, unstake,
};

#[test]
fn a_gap_a_repeat_or_another_order_changes_nothing() {
    let mut h = counted_harness();
    let cmd = stake(&h, acct(1), 10, at(1));
    counted(&mut h, cmd);
    let gap = stake(&h, acct(1), 10, at(3));
    assert_eq!(refused(&mut h, gap), "the staking contract's event 2 is next, not 3");
    let repeat = stake(&h, acct(1), 10, at(1));
    assert_eq!(refused(&mut h, repeat), "the staking contract's event 2 is next, not 1");
    let unnamed = stake(&h, acct(1), 10, None);
    assert_eq!(refused(&mut h, unnamed), "the staking contract's event 2 is next, and the command names no index");
    assert_eq!(counter(&h, InputSource::Staking).count, 1);
    assert_eq!(h.engine.staked(acct(1)), TokenUnits(10));

    // Each source counts on its own: the registry's first event is its 1, whatever the staking contract's count.
    let early = switch(&h, true, at(2));
    assert_eq!(refused(&mut h, early), "the operator registry's event 1 is next, not 2");
    let cmd = switch(&h, true, at(1));
    counted(&mut h, cmd);
    let cmd = stake(&h, acct(1), 10, at(2));
    counted(&mut h, cmd);
    assert_eq!(h.engine.staked(acct(1)), TokenUnits(20));
}

#[test]
fn a_command_refused_on_its_merits_still_consumes_its_event() {
    let mut h = counted_harness();
    let cmd = unstake(&h, acct(1), 10, at(1));
    let events = counted(&mut h, cmd);
    assert!(matches!(&events[..], [Event::StakingRejected { reason: Reject::InsufficientStake, .. }]), "{events:?}");
    // Rotation is off, so the election contradicts the registry state the log holds; the event was emitted all the
    // same, and is not credited.
    let cmd = elect(&h, 1, acct(2), at(1));
    let chain_ref = match &cmd {
        Command::ElectOperator(election) => election.chain_ref.clone(),
        _ => unreachable!(),
    };
    let events = counted(&mut h, cmd);
    assert!(matches!(&events[..], [Event::ElectionRejected { .. }]), "{events:?}");
    assert!(!h.engine.is_staking_credited(&chain_ref));
    let cmd = fault(&h, AccountId([0; 20]), at(1));
    let events = counted(&mut h, cmd);
    assert!(matches!(&events[..], [Event::ElectionRejected { reason, .. }] if reason == "a fault names no member"));
    assert_eq!(InputSource::ALL.map(|source| counter(&h, source).count), [0, 1, 1, 0, 0, 1]);
}

#[test]
fn a_repeated_reference_or_a_command_past_its_caps_consumes_nothing() {
    let mut h = counted_harness();
    let first = stake(&h, acct(1), 10, at(1));
    let chain_ref = match &first {
        Command::Stake { chain_ref, .. } => chain_ref.clone(),
        _ => unreachable!(),
    };
    counted(&mut h, first);
    let again = Command::Stake { account: acct(1), amount: TokenUnits(5), block: block(&h), chain_ref, input: at(2) };
    let events = h.cmd(again);
    assert!(matches!(&events[..], [Event::StakingRejected { reason: Reject::DuplicateReference, .. }]), "{events:?}");
    assert_eq!(counter(&h, InputSource::Staking).count, 1);
    let long = "0x".to_owned() + &"5".repeat(300);
    let capped =
        Command::Stake { account: acct(1), amount: TokenUnits(5), block: block(&h), chain_ref: long, input: at(2) };
    let events = h.cmd(capped);
    assert!(matches!(&events[..], [Event::InputRefused { .. }]), "{events:?}");
    assert_eq!(counter(&h, InputSource::Staking).count, 1);
    let cmd = stake(&h, acct(1), 5, at(2));
    counted(&mut h, cmd);
}

#[test]
fn a_record_the_command_cannot_rebuild_changes_nothing() {
    let mut h = counted_harness();
    let mut unbonded = slash(&h, acct(1), 10, at(1));
    unbonded.bond = None;
    let reason = refused(&mut h, Command::Slash(unbonded));
    assert_eq!(reason, "a counted slash names its slasher, recipient, unstaking and bond");

    let mut unreleased = elect(&h, 1, acct(2), at(1));
    let mut fractional = unreleased.clone();
    if let (Command::ElectOperator(election), Command::ElectOperator(late)) = (&mut unreleased, &mut fractional) {
        election.release = None;
        late.effective_at += 1;
    }
    assert_eq!(refused(&mut h, unreleased), "a counted election names its release");
    let reason = refused(&mut h, fractional);
    assert!(reason.ends_with("is not a whole number of seconds from zero"), "{reason}");

    let mut ungenerated = assign(&h, 20_000, 1, at(1));
    if let Command::AssignTurn(turn) = &mut ungenerated {
        turn.generation = None;
    }
    assert_eq!(refused(&mut h, ungenerated), "a counted turn names its release and generation");

    let mut unweighed = pass(&h, 1, at(1));
    let mut doubled = unweighed.clone();
    let mut undecoded = unweighed.clone();
    if let (Command::PassProposal(a), Command::PassProposal(b), Command::PassProposal(c)) =
        (&mut unweighed, &mut doubled, &mut undecoded)
    {
        a.total_weight = None;
        b.command_bytes = Some(Bytes::from_static(b"{}"));
        c.command = None;
    }
    assert_eq!(refused(&mut h, unweighed), "a counted proposal names its set and weights");
    assert_eq!(refused(&mut h, doubled), "a proposal whose command decodes names no other bytes");
    assert_eq!(refused(&mut h, undecoded), "a counted proposal whose command does not decode names its bytes");
    assert_eq!(h.engine.input_counters(), Some(&crate::support::every(InputCounter::default())));
}

#[test]
fn a_proposal_whose_bytes_do_not_decode_counts_its_bytes() {
    let mut h = counted_harness();
    let mut undecoded = pass(&h, 1, at(1));
    if let Command::PassProposal(passed) = &mut undecoded {
        let bytes = Bytes::from_static(b"not an admin command");
        passed.command = None;
        passed.command_hash = alloy_primitives::keccak256(&bytes);
        passed.command_bytes = Some(bytes);
    }
    let events = counted(&mut h, undecoded);
    assert!(matches!(&events[..], [Event::ProposalRefused { .. }]), "{events:?}");
}

#[test]
fn a_source_the_log_does_not_count_ignores_the_input() {
    let mut h = harness();
    // Before the counters, nothing counts.
    let mirrored = block(&h);
    let cmd = stake(&h, acct(1), 10, at(9));
    assert!(matches!(&h.cmd(cmd)[..], [Event::Staked { .. }]));
    progress(&mut h, mirrored);
    let staking =
        InputCounters { staking: Some(InputCounter { count: 1, hash: B256::repeat_byte(1) }), ..Default::default() };
    assert_eq!(init_at(&mut h, mirrored, block_hash(mirrored), staking), [Event::AdminApplied]);
    for input in [None, at(1), at(7)] {
        let cmd = switch(&h, !h.engine.operator_election().rotation_enabled, input);
        assert!(matches!(&h.cmd(cmd)[..], [Event::RotationSwitched { .. }]));
    }
    assert_eq!(h.engine.input_counters().and_then(|counters| counters.registry), None);
    assert_eq!(counter(&h, InputSource::Staking).count, 1);
}

#[test]
fn a_count_at_its_last_value_refuses_the_next_event() {
    let mut h = harness();
    let last = InputCounters {
        registry: Some(InputCounter { count: u64::MAX - 1, hash: B256::repeat_byte(1) }),
        ..Default::default()
    };
    assert_eq!(init_at(&mut h, FRONTIER, block_hash(FRONTIER), last), [Event::AdminApplied]);
    let cmd = switch(&h, true, at(u64::MAX));
    counted(&mut h, cmd);
    let cmd = switch(&h, false, at(u64::MAX));
    assert_eq!(refused(&mut h, cmd), format!("the operator registry's count {} cannot advance", u64::MAX));
}
