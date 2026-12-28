//! Where votes govern `V108`'s activation, the id is recorded right before the passed vote's activation, after a `Tick`
//! at that stamp applies the handovers due there.

use super::*;

use engine_core::governance::{PassedProposal, command_hash};

/// A day in milliseconds.
const DAY: Millis = 86_400_000;

// The passed vote's `V108` comes due at a stamp where the first of two waiting elections, naming the key in effect, is
// seated, which leaves the second's rotation pending. The `Tick` ahead of the record seats it, so no id is recorded
// there and the node goes on, and the vote's activation is refused for want of the id.
#[test]
fn a_votes_activation_records_no_id_at_a_stamp_that_leaves_an_elections_rotation_pending() {
    let classical = crate::test_support::classical_dev_operator();
    let next = address(INSTALLED_SEED);
    let elections =
        |now: Millis| vec![elected(1, classical.address, now + NOTICE_MS), elected(2, next, now + 30 * DAY)];
    let (dir, clock) = governed_without_turns("pq-key-voted-pending", elections);
    let operator = dev_config().operator().unwrap();
    let mut seq = recover_voting(&dir, &clock, operator);
    clock.advance(Duration::from_millis(120_000));
    seq.trust(sample_around(clock.as_ref())).unwrap();
    let activate = AdminCommand::ActivateProtocol { version: ProtocolVersion::V108 };
    let (command_hash, chain_ref) = (command_hash(&activate), "0x04:0".to_owned());
    let passed = PassedProposal {
        proposal: 4,
        fast: false,
        command_hash,
        command: Some(activate),
        block: 15,
        chain_ref,
        set: None,
        yes_weight: None,
        total_weight: None,
        command_bytes: None,
        input: None,
    };
    let events = seq.sequence(Command::PassProposal(Box::new(passed))).unwrap().expect("admitted");
    let Some(Event::ProposalScheduled { applies_at, .. }) = events.last().cloned() else { panic!("{events:?}") };

    // A minute before the vote applies, the staking mirror's frontier passes the first election's time.
    let first = *seq.engine.operator_election().waiting.first().expect("the first election waits");
    clock.advance(Duration::from_millis((applies_at - 60_000 - clock.now_ms()) as u64));
    seq.trust(sample_around(clock.as_ref())).unwrap();
    let block_time = Some(first.registry_effective_at);
    let progress =
        Command::StakingProgress { block: 30, block_hash: B256::repeat_byte(3), block_time, named_turn: None };
    seq.sequence(progress).unwrap().expect("admitted");
    assert_eq!(seq.engine.operator_bounds().rotation, None, "no rotation is pending before the vote applies");

    clock.advance(Duration::from_millis(60_000));
    seq.trust(sample_around(clock.as_ref())).unwrap();
    seq.sequence(Command::Tick).unwrap().expect("admitted");
    seq.flush().unwrap();
    let written = commands(&log_entries(&dir));
    let applied = written.iter().position(|cmd| matches!(cmd, Command::ApplyProposal(voted) if voted.proposal == 4));
    assert_eq!(written[applied.expect("the vote's activation") - 1], Command::Tick);
    assert!(!recorded_pq_key(&dir));
    assert_eq!(seq.engine.protocol_version(), ProtocolVersion::V107);
    assert_eq!(seq.engine.operator_bounds().rotation.map(|rotation| rotation.address), Some(next));
}
