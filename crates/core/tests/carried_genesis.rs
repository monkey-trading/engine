//! A carried genesis from `V90`, through `Engine::apply`: a new log's genesis takes each entitlement and stake,
//! the staking mirror's frontier, the emission schedule and every award, unpaid, from a source root that proves
//! them, checks the sets complete, and continues the source's emissions with no period before the new log's
//! first command allocating (`carried_genesis/continuation.rs`); every part that does not prove, comes out of
//! order or leaves a value out is refused (`carried_genesis/refusals.rs`); the staking state keeps its total
//! staked from `V90` (`carried_genesis/staked_total.rs`); from `V92` no mirror applies at or below the carried
//! staking frontier (`carried_genesis/frontier.rs`); from `V93` the stakes are mirrored again rather than carried
//! (`carried_genesis/remirror.rs`); and from `V121` such a log's counters start from the source's frontier, the stakes'
//! from zero (`carried_genesis/input_counters.rs`).

mod common;

#[path = "carried_genesis/continuation.rs"]
mod continuation;
#[path = "carried_genesis/fixture.rs"]
mod fixture;
#[path = "carried_genesis/frontier.rs"]
mod frontier;
#[path = "carried_genesis/input_counters.rs"]
mod input_counters;
#[path = "carried_genesis/refusals.rs"]
mod refusals;
#[path = "carried_genesis/remirror.rs"]
mod remirror;
#[path = "carried_genesis/slashes.rs"]
mod slashes;
#[path = "carried_genesis/staked_total.rs"]
mod staked_total;

use alloy_primitives::B256;
use common::{CHAIN_ID, VAULT};
use engine_core::awards::Award;
use engine_core::carry::{CarryPart, CarrySource, MAX_CARRY_ENTRIES, StateCarried};
use engine_core::emissions::TokenUnits;
use engine_core::event::Event;
use engine_core::protocol::ProtocolVersion;
use engine_core::staking::UsdcUnits;
use fixture::{STAKERS, UNSTAKED, carry, destination, source};

#[test]
fn a_carried_genesis_takes_every_value_the_source_root_proves() {
    let mut alpha = source();
    let root = B256::from(alpha.engine.state_root());
    let (parts, totals) = alpha.engine.carry_parts(ProtocolVersion::V90).expect("the source carries");
    let seq = alpha.engine.last_seq().expect("the source has commands");
    let expected = CarrySource { chain_id: CHAIN_ID, vault: VAULT, seq, root };
    assert!(matches!(&parts[0], CarryPart::Begin { source, .. } if *source == expected), "{:?}", parts[0]);
    assert_eq!(parts.last(), Some(&CarryPart::End));

    let mut h = destination(&alpha);
    let events = carry(&mut h, &parts);
    let alpha_emissions = alpha.engine.emissions().expect("the source emits");
    let staked: u128 = STAKERS.iter().map(|(_, amount)| amount).sum::<u128>() - UNSTAKED;
    let carried = StateCarried {
        source: expected,
        accounts: 2 + STAKERS.len() as u64,
        entitled: alpha_emissions.entitled,
        staked: TokenUnits(staked),
        awards: 1,
    };
    assert_eq!((events, totals), (vec![Event::StateCarried(carried), Event::AdminApplied], carried));

    assert_eq!(h.engine.carried_from(), Some(expected));
    assert!(h.engine.carry_progress().is_none());
    assert_eq!(h.engine.entitlements(), alpha.engine.entitlements());
    assert_eq!(h.engine.entitlements().len(), 2, "both traders earned an entitlement");
    assert_eq!(h.engine.staked_balances(), alpha.engine.staked_balances());
    assert_eq!(h.engine.emissions(), Some(alpha_emissions));
    let (ours, theirs) = (h.engine.staking().expect("staked"), alpha.engine.staking().expect("staked"));
    assert_eq!(ours.staked_total, Some(TokenUnits(staked)));
    assert_eq!((ours.mirrored_through, ours.completed_through), (theirs.mirrored_through, theirs.completed_through));
    assert_eq!((ours.config, ours.epoch, ours.distributed), (fixture::staking_config(h.ts), 0, UsdcUnits(0)));
    let unpaid: Vec<Award> =
        alpha.engine.awards().values().map(|award| Award { paid: UsdcUnits(0), ..award.clone() }).collect();
    assert!(alpha.engine.awards()[&0].paid.0 > 0, "the source paid its award in part");
    assert_eq!(h.engine.awards().values().cloned().collect::<Vec<_>>(), unpaid);
    assert!(h.engine.distribution(fixture::RESEARCHER).is_zero(), "distributions are not carried");
}

#[test]
fn the_parts_carry_at_most_the_batch_bound_each_in_increasing_order() {
    let mut alpha = source();
    // Enough stakers that the stakes take two parts.
    for (block, n) in (8..).zip(0..MAX_CARRY_ENTRIES as u8) {
        let mut account = [0xb0; 20];
        account[19] = n;
        let events = fixture::stake(&mut alpha, engine_core::types::AccountId(account), 1, block);
        assert!(matches!(events[..], [Event::Staked { .. }]), "{events:?}");
    }
    let progress = engine_core::command::Command::StakingProgress {
        block: 8 + MAX_CARRY_ENTRIES as u64,
        block_hash: B256::repeat_byte(8),
        block_time: None,
        named_turn: None,
    };
    alpha.cmd(progress);
    alpha.engine.state_root();
    let (parts, totals) = alpha.engine.carry_parts(ProtocolVersion::V90).expect("the source carries");
    let stakes: Vec<usize> = parts
        .iter()
        .filter_map(|part| match part {
            CarryPart::Stakes { entries } => Some(entries.len()),
            _ => None,
        })
        .collect();
    assert_eq!(stakes, [MAX_CARRY_ENTRIES, STAKERS.len()]);
    let mut h = destination(&alpha);
    let events = carry(&mut h, &parts);
    assert_eq!(events[0], Event::StateCarried(totals));
    assert_eq!(h.engine.staked_balances(), alpha.engine.staked_balances());
    // Unit by unit, each entry is checked in a unit, then added in one.
    let stepped = common::micro::replay_both_ways(&h.log);
    let dispatch = stepped.iter().map(|command| command.units_in(engine_core::machine::Phase::Dispatch)).max();
    assert!(dispatch >= Some(2 * MAX_CARRY_ENTRIES), "{dispatch:?}");
}

/// A carried part's entries naming a place no unit can go on from are refused before they change anything, and the
/// walk the part starts steps.
#[test]
fn a_carried_part_no_unit_can_go_on_from_is_refused() {
    use common::micro::{at_phase, copy, with_walk};
    use engine_core::command::{AdminCommand, Command, Sequenced};
    use engine_core::machine::{CommandInput, Phase, StepError};
    use serde_json::json;
    let alpha = source();
    let (parts, _) = alpha.engine.carry_parts(ProtocolVersion::V90).expect("the source carries");
    let mut h = destination(&alpha);
    carry(&mut h, &parts[..1]);
    let CarryPart::Entitlements { entries } = &parts[1] else { panic!("entitlements follow Begin: {:?}", parts[1]) };
    let entitled = h.engine.carry_progress().expect("a carry under way").emissions.entitled;
    let cmd = Command::Admin(AdminCommand::CarryState(parts[1].clone()));
    let mut engine = copy(&h.engine);
    let input = CommandInput::new(Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd }, None);
    let honest = at_phase(&mut engine, &input, Phase::Dispatch);
    let root = engine.state_root();
    // Once every entry is checked, the walk holds the last account and the sum of them all.
    let last = entries.last().map(|entry| entry.account);
    let sum = entries.iter().map(|entry| entry.amount.0).sum::<u128>().to_string();
    let checked = json!({ "at": 0, "checked": true, "last": last, "total": sum });
    let cases = [
        (
            "a walk past the part's entries",
            json!({ "at": entries.len() + 1, "checked": true, "last": last, "total": sum }),
        ),
        ("a sum other than its entries'", json!({ "at": 0, "total": (entitled.0 + 1).to_string() })),
    ];
    for (case, walk) in cases {
        let refused = engine.step(with_walk(&honest, "carry", &walk), &input).map(|(_, report)| report);
        assert_eq!(refused, Err(StepError::Malformed), "{case}");
        assert_eq!(engine.state_root(), root, "{case} changes nothing");
    }
    engine.step(with_walk(&honest, "carry", &json!({ "at": 0 })), &input).expect("a walk a unit can go on from");
    let mut engine = copy(&h.engine);
    let honest = at_phase(&mut engine, &input, Phase::Dispatch);
    engine.step(with_walk(&honest, "carry", &checked), &input).expect("a checked walk a unit can go on from");
    // The same checked walk of a part whose first entry's proof fails: its first unit would refuse the part.
    let mut forged = entries.clone();
    forged[0].siblings.push(B256::repeat_byte(0x99));
    let cmd = Command::Admin(AdminCommand::CarryState(CarryPart::Entitlements { entries: forged }));
    let input = CommandInput::new(Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd }, None);
    let mut engine = copy(&h.engine);
    let honest = at_phase(&mut engine, &input, Phase::Dispatch);
    let refused = engine.step(with_walk(&honest, "carry", &checked), &input).map(|(_, report)| report);
    assert_eq!(refused, Err(StepError::Malformed), "a checked walk adding an entry that does not prove");
}
