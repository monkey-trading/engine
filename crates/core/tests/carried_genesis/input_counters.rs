//! From `V121`, a carried genesis's counters: the registry's read at the source's frontier and nowhere else, the
//! staking contract's counted again from zero as its stakes are mirrored again, and no registry event consumed while
//! they are.

use alloy_primitives::B256;
use engine_core::command::{AdminCommand, Command};
use engine_core::emissions::TokenUnits;
use engine_core::event::Event;
use engine_core::inputs::{InputCounter, InputCounters, InputCountersInit, InputSource, MirroredInput};
use engine_core::protocol::ProtocolVersion;
use engine_core::staking::StakingCheckpoint;

use crate::common::Harness;
use crate::fixture::{STAKERS, UNSTAKED, carry, destination_at, refusal, source};

/// The registry's count and hash at the source's frontier, as the custody quorum reads them.
const REGISTRY: InputCounter = InputCounter { count: 4, hash: B256::repeat_byte(0x4e) };

/// A log at the latest version whose genesis carried the source fixture, its stakes still to mirror again, and the
/// source's completed frontier.
fn carried() -> (Harness, StakingCheckpoint) {
    let alpha = source();
    let through = alpha.engine.staking().and_then(|staking| staking.completed_through).expect("a completed scan");
    let (parts, _) = alpha.engine.carry_parts(ProtocolVersion::LATEST).expect("the source carries");
    let mut h = destination_at(&alpha, ProtocolVersion::LATEST);
    carry(&mut h, &parts);
    assert!(h.engine.remirroring());
    (h, through)
}

/// The node's `InitInputCounters` at `block` of the source's frontier, the registry at `REGISTRY`.
fn init(h: &mut Harness, through: StakingCheckpoint, block: u64, staking: Option<InputCounter>) -> Vec<Event> {
    let counters = InputCounters { staking, registry: Some(REGISTRY), ..InputCounters::default() };
    let init = InputCountersInit { block, block_hash: through.block_hash, counters };
    h.cmd(Command::Admin(AdminCommand::InitInputCounters(init)))
}

/// The input naming event `index`, emitted at the source's frontier's time.
fn at(index: u64, through: StakingCheckpoint) -> Option<MirroredInput> {
    Some(MirroredInput { index, time: (through.time.expect("a timed frontier") / 1_000) as u64 })
}

/// The counter of `source`.
fn counter(h: &Harness, source: InputSource) -> InputCounter {
    h.engine.input_counters().and_then(|counters| counters.get(source)).expect("counted")
}

#[test]
fn a_carried_genesis_counts_its_stakes_mirrored_again_from_zero() {
    let (mut h, through) = carried();
    let reason = "the staking contract's count starts at zero while its stakes are mirrored again";
    let counted = Some(InputCounter { count: 3, hash: B256::repeat_byte(3) });
    assert_eq!(refusal(&init(&mut h, through, through.block, counted)), reason);
    let reason = format!(
        "while the carried stakes are mirrored again, the counters are read at the source's frontier block {} {}",
        through.block, through.block_hash
    );
    for block in [through.block - 1, through.block + 1] {
        assert_eq!(refusal(&init(&mut h, through, block, Some(InputCounter::default()))), reason);
    }
    assert_eq!(init(&mut h, through, through.block, Some(InputCounter::default())), [Event::AdminApplied]);

    for (n, (account, amount)) in (1..).zip(STAKERS) {
        let chain_ref = format!("0xstake:{n}");
        let stake = Command::Stake { account, amount: TokenUnits(amount), block: n, chain_ref, input: at(n, through) };
        assert!(matches!(h.cmd(stake).last(), Some(Event::Staked { .. })));
        assert_eq!(counter(&h, InputSource::Staking).count, n);
    }
    // The registry's next event waits for the stakes: it is refused and consumes nothing.
    let switch = |h: &Harness| Command::SwitchRotation {
        enabled: true,
        election_cancelled: false,
        block: through.block + 1,
        chain_ref: format!("0xrotation:{}", h.log.len()),
        input: at(REGISTRY.count + 1, through),
    };
    let events = h.cmd(switch(&h));
    assert!(
        matches!(&events[..], [Event::ElectionRejected { reason, .. }] if reason.contains("mirrored again")),
        "{events:?}"
    );
    assert_eq!(counter(&h, InputSource::Registry), REGISTRY);

    let (account, _) = STAKERS[0];
    let input = at(STAKERS.len() as u64 + 1, through);
    let chain_ref = "0xunstake:4".to_owned();
    let unstake = Command::Unstake { account, amount: TokenUnits(UNSTAKED), block: 4, chain_ref, input };
    assert!(matches!(h.cmd(unstake).last(), Some(Event::Unstaked { .. })));
    let (block, block_hash, block_time) = (through.block, through.block_hash, through.time);
    assert!(h.cmd(Command::StakingProgress { block, block_hash, block_time, named_turn: None }).is_empty());
    assert!(!h.engine.remirroring());
    let events = h.cmd(switch(&h));
    assert!(matches!(&events[..], [Event::RotationSwitched { .. }]), "{events:?}");
    assert_eq!(counter(&h, InputSource::Registry).count, REGISTRY.count + 1);
}

#[test]
fn the_staking_count_cannot_start_at_zero_once_a_stake_is_mirrored_again() {
    let (mut h, through) = carried();
    let (account, amount) = STAKERS[0];
    let stake = Command::Stake { account, amount: TokenUnits(amount), block: 1, chain_ref: "0xs".into(), input: None };
    assert!(matches!(h.cmd(stake).last(), Some(Event::Staked { .. })));
    let reason = "the staking contract's count cannot start at zero once a stake is mirrored again";
    assert_eq!(refusal(&init(&mut h, through, through.block, Some(InputCounter::default()))), reason);
    assert_eq!(init(&mut h, through, through.block, None), [Event::AdminApplied]);
}
