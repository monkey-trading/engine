//! From `V110` a slash mirrors as an unstake does, so a carried genesis's stakes, mirrored again from the staking
//! contract's deployment, reach the source's total only with the source's slashes in them.

use alloy_primitives::B256;
use engine_core::Fixed;
use engine_core::command::{AdminCommand, Command};
use engine_core::emissions::{EmissionSchedule, TokenUnits};
use engine_core::event::Event;
use engine_core::protocol::ProtocolVersion;
use engine_core::staking::StakeSlash;
use engine_core::types::AccountId;

use crate::common::Harness;
use crate::fixture::{carry, destination_at, genesis, refusal, stake, staking_config};

const STAKER: AccountId = AccountId([0x51; 20]);
const OTHER: AccountId = AccountId([0x52; 20]);

/// Mirrors a slash of `amount` from `account` in `block`.
fn slash(h: &mut Harness, account: AccountId, amount: u128, block: u64) -> Vec<Event> {
    let chain_ref = format!("0xslash:{block}");
    h.cmd(Command::Slash(StakeSlash {
        account,
        amount: TokenUnits(amount),
        block,
        chain_ref,
        slasher: None,
        recipient: None,
        unstaking: None,
        bond: None,
        input: None,
    }))
}

/// The staking contract's events: two stakes, then a slash of part of the first.
fn mirror(h: &mut Harness, slashed: bool) {
    assert!(matches!(stake(h, STAKER, 300, 1).last(), Some(Event::Staked { .. })));
    assert!(matches!(stake(h, OTHER, 100, 2).last(), Some(Event::Staked { .. })));
    if slashed {
        assert_eq!(slash(h, STAKER, 120, 3).last(), Some(&Event::Slashed { account: STAKER, amount: TokenUnits(120) }));
    }
}

fn frontier(h: &mut Harness, block: u64) -> Vec<Event> {
    let block_hash = B256::repeat_byte(block as u8);
    h.cmd(Command::StakingProgress { block, block_hash, block_time: Some(h.ts), named_turn: None })
}

/// A `V110` source whose staking contract slashed: emissions and staking initialised, the stakes and the slash
/// mirrored and the frontier completed past them.
fn source() -> Harness {
    let mut h = genesis(ProtocolVersion::V110);
    h.cmd(Command::HouseCapital { amount: Fixed::from_int(1_000_000), chain_ref: "genesis".into() });
    h.operator_admin(AdminCommand::InitEmissions(EmissionSchedule { start_ms: h.ts, period_budget: TokenUnits(1) }));
    h.operator_admin(AdminCommand::InitStaking(staking_config(h.ts)));
    mirror(&mut h, true);
    assert!(!frontier(&mut h, 3).iter().any(|event| matches!(event, Event::AdminRejected { .. })));
    h.engine.state_root();
    h
}

#[test]
fn stakes_mirrored_again_reach_the_sources_total_only_with_its_slashes() {
    let alpha = source();
    let (parts, totals) = alpha.engine.carry_parts(ProtocolVersion::V110).expect("the source carries");
    assert_eq!(totals.staked, TokenUnits(280));

    let mut without = destination_at(&alpha, ProtocolVersion::V110);
    carry(&mut without, &parts);
    mirror(&mut without, false);
    let events = frontier(&mut without, 3);
    assert_eq!(
        refusal(&events),
        "the stakes mirrored again sum to 400 at block 3, not the source's total of 280",
        "a re-mirror that missed the slash holds"
    );
    assert!(without.engine.remirroring());

    let mut with = destination_at(&alpha, ProtocolVersion::V110);
    carry(&mut with, &parts);
    mirror(&mut with, true);
    assert!(!frontier(&mut with, 3).iter().any(|event| matches!(event, Event::AdminRejected { .. })));
    assert!(!with.engine.remirroring());
    assert_eq!(with.engine.staked(STAKER), TokenUnits(180));
    assert_eq!(with.engine.staking().and_then(|staking| staking.carried_through), Some(3));
}
