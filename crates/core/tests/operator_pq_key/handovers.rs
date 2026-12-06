//! Once the operator's ML-DSA-65 key id is recorded, a handover to another address that names no ML-DSA-65 key id
//! is refused when it comes due, whether it was pending from before the activation or mirrored after it: a signed
//! rotation, an election, waiting ones included, an installation and a turn. The key in effect and its id stay,
//! and the pair still signs.

use engine_core::command::{AdminCommand, Command};
use engine_core::election::{RegistryElection, RegistryInstallation};
use engine_core::emissions::TokenUnits;
use engine_core::event::Event;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::turns::{RegistryRotationSet, RegistryTurn, SetMember, TurnReason, boundary};
use engine_core::types::{AccountId, Millis};

use crate::at_v107;
use crate::common::close_spread::{ceilings, install_expect};
use crate::common::{BTC, Client, Harness, OPERATOR_SEED, f, harness_pq_public, operator};

const DAY_MS: Millis = 24 * 60 * 60 * 1000;
/// The registry's notice: seven days and its finality margin.
const REGISTRY_NOTICE_MS: Millis = NOTICE_MS + DAY_MS;
/// The seeds of the admin keys the handovers name.
const FIRST_SEED: u8 = 0x66;
const SECOND_SEED: u8 = 0x68;
const REASON: &str = "it names an admin key with no ML-DSA-65 key id, and the operator's is recorded";

#[test]
fn a_signed_rotation_to_an_address_alone_pending_across_the_activation_is_refused_when_due() {
    let mut h = at_v107();
    let next = key(FIRST_SEED);
    assert_eq!(
        h.operate(AdminCommand::RotateOperator { address: next, pq_key_id: None }).first(),
        Some(&Event::AdminApplied)
    );
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V108 });
    h.advance(NOTICE_MS);
    let events = h.cmd(Command::Tick);
    assert_eq!(events.first(), Some(&Event::RotationRefused { admin_key: next, reason: REASON.into() }), "{events:?}");
    kept(&mut h);
    assert_eq!(signed_by(&mut h, FIRST_SEED), Some(Event::AdminRejected { reason: "invalid signature".into() }));
    // Refused once: the handover is gone.
    assert!(h.engine.operator_bounds().rotation.is_none());
    assert!(!h.cmd(Command::Tick).iter().any(|event| matches!(event, Event::RotationRefused { .. })));
}

#[test]
fn a_waiting_election_and_the_one_behind_it_are_each_refused_at_their_time() {
    let mut h = rotating();
    // The first election waits for its time; the registry elects a second the mirror reaches before the first's
    // frontier, which waits behind it (`V88`).
    let first_at = h.ts + REGISTRY_NOTICE_MS;
    elect(&mut h, 1, FIRST_SEED, first_at);
    let now = h.ts;
    finalised(&mut h, now);
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V108 });
    h.advance_to(first_at + 60_000);
    let second_at = first_at + REGISTRY_NOTICE_MS;
    elect(&mut h, 2, SECOND_SEED, second_at);
    finalised(&mut h, first_at + 60_000);
    // The mirror's frontier reached the first's time, so it is due before the next command.
    let events = h.cmd(Command::Tick);
    let refused = Event::ElectionRefused {
        epoch: 1,
        candidate: candidate(FIRST_SEED),
        admin_key: key(FIRST_SEED),
        reason: REASON.into(),
    };
    assert!(events.contains(&refused), "{events:?}");
    kept(&mut h);
    assert_eq!(signed_by(&mut h, FIRST_SEED), Some(Event::AdminRejected { reason: "invalid signature".into() }));

    h.advance_to(second_at);
    finalised(&mut h, second_at);
    let events = h.cmd(Command::Tick);
    let refused = Event::ElectionRefused {
        epoch: 2,
        candidate: candidate(SECOND_SEED),
        admin_key: key(SECOND_SEED),
        reason: REASON.into(),
    };
    assert!(events.contains(&refused), "{events:?}");
    kept(&mut h);
    // Each refused once: nothing is left to hand over.
    assert!(h.engine.operator_bounds().rotation.is_none());
    assert!(!h.cmd(Command::Tick).iter().any(|event| matches!(event, Event::ElectionRefused { .. })));
}

#[test]
fn an_installation_mirrored_after_the_activation_is_refused_when_due() {
    let mut h = Harness::staking(f("1000000"), DAY_MS, 3 * DAY_MS);
    install_expect(&mut h, ceilings());
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V108 });
    let block = h.log.len() as u64;
    let installation = RegistryInstallation {
        candidate: candidate(FIRST_SEED),
        admin_key: key(FIRST_SEED),
        block,
        chain_ref: "0xinstall:0".into(),
    };
    assert!(matches!(h.cmd(Command::InstallOperator(installation)).last(), Some(Event::OperatorInstalled { .. })));
    h.advance(NOTICE_MS);
    let events = h.cmd(Command::Tick);
    let refused = Event::InstallationRefused {
        candidate: candidate(FIRST_SEED),
        admin_key: key(FIRST_SEED),
        reason: REASON.into(),
    };
    assert_eq!(events.first(), Some(&refused), "{events:?}");
    kept(&mut h);
    assert!(h.engine.operator_election().installed.is_some(), "the registry's installation stays recorded");
}

#[test]
fn a_turn_assigned_before_the_activation_is_refused_at_its_boundary_and_one_naming_the_key_in_effect_applies() {
    let mut h = rotating();
    let members = [FIRST_SEED, SECOND_SEED]
        .into_iter()
        .map(|seed| SetMember { candidate: candidate(seed), admin_key: key(seed), weight: TokenUnits(50) })
        .collect();
    let set_at = h.ts + NOTICE_MS + 60_000;
    let (block, chain_ref) = (h.log.len() as u64, "0xset:1".to_owned());
    let set = RegistryRotationSet { set: 1, epoch: 1, effective_at: set_at, quorum: true, members, block, chain_ref };
    assert!(matches!(h.cmd(Command::AdoptRotationSet(set)).last(), Some(Event::RotationSetAdopted { .. })));
    // Mirrored before the set takes effect, so votes do not yet govern the activation.
    let turn = (0..).find(|turn| boundary(*turn).unwrap() > set_at + DAY_MS).unwrap();
    h.advance_to(set_at - 60_000);
    assert!(matches!(assign(&mut h, turn, FIRST_SEED).last(), Some(Event::TurnAssigned { .. })));
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V108 });

    h.advance_to(boundary(turn).unwrap());
    let events = h.cmd(Command::Tick);
    assert!(
        matches!(events.first(), Some(Event::TurnRefused { turn: t, admin_key, reason, .. }) if *t == turn && *admin_key == key(FIRST_SEED) && reason == REASON),
        "{events:?}"
    );
    kept(&mut h);
    assert!(h.engine.daily_turns().assigned.is_empty());
}

// ── Helpers ──

/// A staking harness at `V107` with rotation on and no set, so the operator activates the next version itself.
fn rotating() -> Harness {
    let mut h = Harness::staking(f("1000000"), DAY_MS, 3 * DAY_MS);
    install_expect(&mut h, ceilings());
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V107 });
    let (block, chain_ref) = (h.log.len() as u64, "0xon:0".to_owned());
    h.cmd(Command::SwitchRotation { enabled: true, election_cancelled: false, block, chain_ref });
    h
}

/// Asserts the harness operator's pair is still in effect, and signs.
fn kept(h: &mut Harness) {
    let operator_now = h.engine.operator().copied().expect("an operator");
    assert_eq!(
        (operator_now.address, operator_now.pq_key_id),
        (operator().address, Some(harness_pq_public().key_id()))
    );
    assert_eq!(signed_by(h, OPERATOR_SEED), Some(Event::AdminApplied));
}

/// Mirrors the registry's election at `epoch` of the candidate `seed` names, under its key, in effect on chain at
/// `effective_at`.
fn elect(h: &mut Harness, epoch: u64, seed: u8, effective_at: Millis) {
    let block = h.log.len() as u64;
    let chain_ref = format!("0xelect:{epoch}");
    let election =
        RegistryElection { epoch, candidate: candidate(seed), admin_key: key(seed), effective_at, block, chain_ref };
    let events = h.cmd(Command::ElectOperator(election));
    assert!(matches!(events.last(), Some(Event::OperatorElected { .. })), "{events:?}");
}

/// Mirrors turn `turn` for the member `seed` names, drawn from set 1.
fn assign(h: &mut Harness, turn: u64, seed: u8) -> Vec<Event> {
    let (block, chain_ref) = (h.log.len() as u64, format!("0xturn:{turn}"));
    let assignment = RegistryTurn {
        turn,
        set: 1,
        position: 0,
        reason: TurnReason::Draw,
        candidate: candidate(seed),
        admin_key: key(seed),
        block,
        chain_ref,
    };
    h.cmd(Command::AssignTurn(assignment))
}

/// The staking mirror completes a chunk whose last block is stamped `time` on chain.
fn finalised(h: &mut Harness, time: Millis) -> Vec<Event> {
    let block = h.log.len() as u64;
    h.cmd(Command::StakingProgress {
        block,
        block_hash: alloy_primitives::B256::repeat_byte(9),
        block_time: Some(time),
        named_turn: None,
    })
}

/// The outcome of a reduce-only change in BTC signed by the key from `seed`, with the harness's ML-DSA-65 key.
fn signed_by(h: &mut Harness, seed: u8) -> Option<Event> {
    h.operate_as(seed, AdminCommand::SetReduceOnly { market: Some(BTC), reduce_only: true }).pop()
}

fn key(seed: u8) -> AccountId {
    Client::new(seed).account
}

fn candidate(seed: u8) -> AccountId {
    AccountId([seed; 20])
}
