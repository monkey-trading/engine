//! From `V110`, a dispute contract's slash of an account's stake and pending unstake mirrors as an unstake does: it
//! lowers the account's mirrored stake and the total, credited once, and the next close distributes on what is left.
//! Before `V110` it is refused.

use engine_core::command::{AdminCommand, Command};
use engine_core::emissions::TokenUnits;
use engine_core::event::{Event, Reject};
use engine_core::protocol::ProtocolVersion;
use engine_core::staking::StakeSlash;
use engine_core::types::AccountId;

use crate::common::Harness;
use crate::support::{EXCESS, close_at, closed, end_of, frontier, harness, paid, stake};

const SLASHED: AccountId = AccountId([0xb1; 20]);
const KEPT: AccountId = AccountId([0xb2; 20]);

fn slash(h: &mut Harness, account: AccountId, amount: u128, chain_ref: &str) -> Vec<Event> {
    let block = h.log.len() as u64;
    h.cmd(Command::Slash(StakeSlash {
        account,
        amount: TokenUnits(amount),
        block,
        chain_ref: chain_ref.into(),
        slasher: None,
        recipient: None,
        unstaking: None,
        bond: None,
        input: None,
    }))
}

fn rejected(events: &[Event]) -> Option<&Reject> {
    match events {
        [Event::StakingRejected { reason, .. }] => Some(reason),
        _ => None,
    }
}

#[test]
fn a_slash_lowers_the_stake_and_the_total_once_and_is_refused_before_v110() {
    let mut h = harness(ProtocolVersion::V109);
    stake(&mut h, SLASHED, 300);
    stake(&mut h, KEPT, 100);
    assert_eq!(rejected(&slash(&mut h, SLASHED, 120, "0xslash:0")), Some(&Reject::SlashUnsupported));
    assert_eq!(h.engine.staked(SLASHED), TokenUnits(300));
    assert!(!h.engine.is_staking_credited("0xslash:0"), "a refused slash is not credited");

    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V110 });
    assert_eq!(
        slash(&mut h, SLASHED, 120, "0xslash:0"),
        [Event::Slashed { account: SLASHED, amount: TokenUnits(120) }]
    );
    assert_eq!(h.engine.staked(SLASHED), TokenUnits(180));
    assert_eq!(h.engine.staking().and_then(|staking| staking.staked_total), Some(TokenUnits(280)));
    assert_eq!(rejected(&slash(&mut h, SLASHED, 1, "0xslash:0")), Some(&Reject::DuplicateReference));
    assert_eq!(rejected(&slash(&mut h, SLASHED, 0, "0xslash:1")), Some(&Reject::InvalidAmount));
    assert_eq!(rejected(&slash(&mut h, SLASHED, 181, "0xslash:2")), Some(&Reject::InsufficientStake));

    assert_eq!(
        slash(&mut h, SLASHED, 180, "0xslash:3"),
        [Event::Slashed { account: SLASHED, amount: TokenUnits(180) }]
    );
    assert!(!h.engine.staked_balances().contains_key(&SLASHED), "a stake slashed to nothing leaves the balances");
    assert_eq!(h.engine.staking().and_then(|staking| staking.staked_total), Some(TokenUnits(100)));
}

#[test]
fn the_next_close_distributes_on_the_stake_a_slash_left() {
    let mut h = harness(ProtocolVersion::V110);
    let start = end_of(&h, 7);
    close_at(&mut h, start);
    stake(&mut h, SLASHED, 300);
    stake(&mut h, KEPT, 100);
    frontier(&mut h, start + 1);
    assert_eq!(
        slash(&mut h, SLASHED, 200, "0xslash:0"),
        [Event::Slashed { account: SLASHED, amount: TokenUnits(200) }]
    );

    let events = close_at(&mut h, start + crate::support::DAY_MS);
    // Rotation is on, so the operator in office takes a fifth; the stakers share the rest equally.
    assert_eq!(closed(&events), Some((EXCESS, EXCESS)));
    assert_eq!(paid(&h, SLASHED), EXCESS / 5 * 4 / 2);
    assert_eq!(paid(&h, KEPT), EXCESS / 5 * 4 / 2);
}
