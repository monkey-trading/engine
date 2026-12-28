//! The staking epoch close one member a unit: an account for the reserves, then each stake summed and each staker's
//! share credited, an activation's close before the state its version moves into leaves; and the awards one a unit,
//! searched by id for an advisory a vote approves and paid from a close, oldest first.

use engine_core::awards::{AwardApproval, Severity};
use engine_core::command::{AdminCommand, Command};
use engine_core::eip712::B256;
use engine_core::emissions::TokenUnits;
use engine_core::event::Event;
use engine_core::machine::Phase;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::AccountId;

use crate::common::micro::{Stepped, apply_both_ways, replay_both_ways};
use crate::common::notes::{apply, close_due, governed, holder, pass, switch_rotation, voting};
use crate::common::{Harness, harness_pq_public};

/// The researcher the awards are credited to.
const RESEARCHER: AccountId = AccountId([0x7e; 20]);

/// `voting`'s two stakers and `stakers` more beside them, `accounts` funded clients, and the house 10,000,000 USD above
/// its floor: the units of the tick that closes the first epoch.
fn close(accounts: u8, stakers: u8) -> Stepped {
    let mut h = voting(ProtocolVersion::LATEST, "90000000");
    for n in 0..accounts {
        holder(&mut h, 0x50 + n, "1000");
    }
    for n in 0..stakers {
        stake(&mut h, AccountId([0xb0 + n; 20]));
    }
    let events = close_due(&mut h);
    let paid = events.iter().filter(|event| matches!(event, Event::DistributionAllocated { .. })).count();
    assert_eq!(paid, 2 + usize::from(stakers), "the close pays every staker: {events:?}");
    replay_both_ways(&h.log).pop().expect("the tick that closes the epoch")
}

/// Mirrors a stake of one base unit for `account`.
fn stake(h: &mut Harness, account: AccountId) {
    let (block, chain_ref) = (h.log.len() as u64, format!("0xstake:{}", h.log.len()));
    let events = h.cmd(Command::Stake { account, amount: TokenUnits(1), block, chain_ref, input: None });
    assert!(matches!(events[..], [Event::Staked { .. }]), "{events:?}");
}

#[test]
fn the_close_walks_one_account_a_unit_for_the_reserves_and_each_staker_twice() {
    let units = |accounts, stakers| close(accounts, stakers).units_in(Phase::StakingClose);
    let base = units(3, 0);
    assert_eq!(units(4, 0), base + 1, "an account more is a unit more of the reserves' walk");
    assert_eq!(units(3, 1), base + 2, "a staker more is a unit more of the stakes' sum and one of the credits");
}

/// A Low award for `RESEARCHER` naming `advisory`.
fn award(advisory: &str) -> AdminCommand {
    let approval = AwardApproval {
        recipient: RESEARCHER,
        severity: Severity::Low,
        advisory: advisory.into(),
        amount: Severity::Low.amount(),
    };
    AdminCommand::ApproveAward(approval)
}

/// Votes the awards naming `advisories` in turn, each passed, applied once its notice has run and approved or refused,
/// then closes the epochs ended: the units of each approval or refusal and of the close.
fn awarded(advisories: &[&str]) -> (Vec<Stepped>, Stepped) {
    let mut h = governed(ProtocolVersion::LATEST, "90000000");
    for (proposal, advisory) in (10..).zip(advisories) {
        let command = award(advisory);
        let events = pass(&mut h, proposal, false, &command);
        assert!(matches!(events.last(), Some(Event::ProposalScheduled { .. })), "{events:?}");
        h.advance(NOTICE_MS);
        while h.engine.catch_up_pending(h.ts) {
            h.cmd(Command::Tick);
        }
        apply(&mut h, proposal, &command);
    }
    let events = close_due(&mut h);
    assert!(events.iter().any(|event| matches!(event, Event::DistributionEpochClosed { .. })), "{events:?}");
    let mut stepped = replay_both_ways(&h.log);
    let close = stepped.pop().expect("the tick that closes the epochs");
    let outcome = |event: &Event| matches!(event, Event::AwardApproved(_) | Event::AdminRejected { .. });
    let applied = stepped.into_iter().filter(|command| command.events.iter().any(outcome)).collect();
    (applied, close)
}

#[test]
fn an_approval_searches_the_awards_one_a_unit_and_stops_at_its_advisory_in_any_case() {
    let (approvals, _) = awarded(&["GHSA-aaaa-0001", "GHSA-aaaa-0002", "GHSA-aaaa-0003", "ghsa-AAAA-0002"]);
    let units: Vec<usize> = approvals.iter().map(|command| command.units_in(Phase::Dispatch)).collect();
    // The `n`th approval compares the `n` awards before it, the first unit taking the proposal, and one unit more finds
    // none left and queues it; the duplicate stops at the second award, which names its advisory.
    assert_eq!(units, [1, 2, 3, 2], "{approvals:?}");
    assert!(approvals[3].events.iter().any(|event| matches!(event, Event::AdminRejected { .. })));
}

#[test]
fn a_close_pays_the_awards_one_a_unit_oldest_first() {
    // The same votes, three approved or one approved and two refused as duplicates.
    let (_, three) = awarded(&["GHSA-bbbb-0001", "GHSA-bbbb-0002", "GHSA-bbbb-0003"]);
    let (_, one) = awarded(&["GHSA-bbbb-0001", "ghsa-BBBB-0001", "GHSA-BBBB-0001"]);
    let paid = |close: &Stepped| -> Vec<u64> {
        close
            .events
            .iter()
            .filter_map(|event| if let Event::AwardPaid(paid) = event { Some(paid.award) } else { None })
            .collect()
    };
    assert_eq!((paid(&three), paid(&one)), (vec![0, 1, 2], vec![0]), "oldest first");
    assert_eq!(three.units_in(Phase::StakingClose), one.units_in(Phase::StakingClose) + 2, "an award a unit");
}

#[test]
fn an_activation_that_changes_the_reserves_closes_its_epochs_before_it_moves_state_into_leaves() {
    // Under `V82` the activation crosses `V83`, which changes the reserves, and `V114`, which moves state into leaves,
    // among it the rotation set, kept once rotation is off and the node's own activation applies.
    let mut h = governed(ProtocolVersion::V82, "90000000");
    switch_rotation(&mut h, false);
    let address = h.engine.operator().expect("an operator").address;
    h.admin(AdminCommand::SetOperatorPqKey { address, pq_key_id: harness_pq_public().key_id() });
    holder(&mut h, 0x50, "1000");
    let end = h.engine.staking().expect("staking is initialised").config.epoch_end(0);
    h.advance_to(end);
    let progress = Command::StakingProgress {
        block: h.log.len() as u64,
        block_hash: B256::repeat_byte(9),
        block_time: Some(end),
        named_turn: None,
    };
    h.cmd(progress);
    let activation = Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST });
    let ts = h.ts;
    let (events, units) = apply_both_ways(&mut h.engine, ts, activation, true);
    assert!(events.contains(&Event::AdminApplied), "{events:?}");
    assert!(events.iter().any(|event| matches!(event, Event::DistributionEpochClosed { epoch: 0, .. })), "{events:?}");
    // The activation, the close one member a unit, then the entries moved one a unit.
    assert!(units.units_in(Phase::Early) > 4, "{:?}", units.phases);
}
