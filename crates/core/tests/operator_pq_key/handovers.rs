//! From `V108`, once the operator's ML-DSA-65 key id is recorded, a handover to another address that names no
//! ML-DSA-65 key id is refused when it comes due: an election, waiting ones included, an installation and a turn,
//! assigned before the activation or after it. The key in effect and its id stay, and the pair still signs. No signed
//! rotation is refused so: `V108` cannot activate over a pending one.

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

pub(crate) const DAY_MS: Millis = 24 * 60 * 60 * 1000;
/// The registry's notice: seven days and its finality margin.
pub(crate) const REGISTRY_NOTICE_MS: Millis = NOTICE_MS + DAY_MS;
/// The seeds of the admin keys the handovers name.
const FIRST_SEED: u8 = 0x66;
const SECOND_SEED: u8 = 0x68;
/// The candidate an election seats under the incumbent's key before the activation.
const INCUMBENT: AccountId = AccountId([0x77; 20]);
pub(crate) const REASON: &str = "it names an admin key with no ML-DSA-65 key id, and the operator's is recorded";

// No signed rotation naming an address alone is ever refused when due: `V108` cannot activate over one pending, as
// the id it needs is not recorded while a rotation is pending, and once the id is recorded a rotation names a pair.
#[test]
fn v108_cannot_activate_over_a_pending_address_only_rotation_and_does_once_it_applies() {
    let mut h = at_v107();
    let next = key(FIRST_SEED);
    let rotation = AdminCommand::RotateOperator { address: next, pq_key_id: None };
    assert_eq!(h.operate(rotation).first(), Some(&Event::AdminApplied));
    let pq_key_id = harness_pq_public().key_id();
    let record = |address| Command::Admin(AdminCommand::SetOperatorPqKey { address, pq_key_id });
    let activation = Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V108 });
    let refusals = [
        "an ML-DSA-65 key id is not recorded while a rotation is pending",
        "protocol V108 needs the operator's ML-DSA-65 key id recorded first",
    ];
    for (cmd, reason) in [record(operator().address), activation.clone()].into_iter().zip(refusals) {
        assert_eq!(crate::rejection(&crate::raw(&mut h, cmd)), reason);
    }
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V107);

    // Once the rotation applies, the id records beside the address it gave the key, and `V108` activates.
    h.advance(NOTICE_MS);
    h.cmd(Command::Tick);
    assert_eq!(h.engine.operator().map(|operator| operator.address), Some(next));
    for cmd in [record(next), activation] {
        assert_eq!(crate::raw(&mut h, cmd).first(), Some(&Event::AdminApplied));
    }
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V108);
}

#[test]
fn a_waiting_election_and_the_one_behind_it_are_each_refused_at_their_time() {
    let mut h = rotating();
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V108 });
    // The first election waits for its time; the registry elects a second the mirror reaches before the first's
    // frontier, which waits behind it (`V88`).
    let first_at = h.ts + REGISTRY_NOTICE_MS;
    elect(&mut h, 1, FIRST_SEED, first_at);
    let now = h.ts;
    finalised(&mut h, now);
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
    // Unit by unit, each refusal is emitted as its election is read.
    crate::common::micro::replay_both_ways(&h.log);
}

#[test]
fn elections_due_together_are_each_refused_and_the_incumbents_candidate_keeps_its_seat() {
    let mut h = rotating();
    // An election naming the key in effect seats its candidate under the incumbent's key.
    let seated_at = h.ts + REGISTRY_NOTICE_MS;
    let incumbent = RegistryElection {
        epoch: 1,
        candidate: INCUMBENT,
        admin_key: operator().address,
        admin_pq_key_id: None,
        effective_at: seated_at,
        block: h.log.len() as u64,
        chain_ref: "0xelect:1".into(),
        release: None,
        input: None,
    };
    assert!(matches!(h.cmd(Command::ElectOperator(incumbent)).last(), Some(Event::OperatorElected { .. })));
    h.advance_to(seated_at);
    finalised(&mut h, seated_at);
    h.cmd(Command::Tick);
    assert_eq!(h.engine.operator_candidate(), Some(INCUMBENT));
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V108 });

    // Two elections, the first waiting behind the second, whose times both come by one command: each is refused,
    // in turn, and the operator's share and time in office stay with the incumbent's candidate.
    assert_eq!(
        due_together(&mut h, [(2, FIRST_SEED), (3, SECOND_SEED)]),
        [refusal(2, FIRST_SEED), refusal(3, SECOND_SEED)]
    );
    kept(&mut h);
    assert_eq!(h.engine.operator_candidate(), Some(INCUMBENT));
    let before = served(&h, INCUMBENT);
    h.advance(60_000);
    assert!(!h.cmd(Command::Tick).iter().any(|event| matches!(event, Event::ElectionRefused { .. })));
    assert!(served(&h, INCUMBENT) > before, "the incumbent's candidate serves on");
    for other in [operator().address, candidate(FIRST_SEED), candidate(SECOND_SEED)] {
        assert_eq!(served(&h, other), 0, "{other} serves no time");
    }
    // When the later one names the key in effect, only the first is refused, and the later one's candidate is seated.
    assert_eq!(due_together(&mut h, [(4, FIRST_SEED), (5, OPERATOR_SEED)]), [refusal(4, FIRST_SEED)]);
    kept(&mut h);
    assert_eq!(h.engine.operator_candidate(), Some(candidate(OPERATOR_SEED)));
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
        admin_pq_key_id: None,
        block,
        chain_ref: "0xinstall:0".into(),
        release: None,
        input: None,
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

// A refused installation hands over no key, but its mirror follows the registry on chain, which ends the drawn turns
// and supersedes the elections whatever the engine does with the key: the turns end, the seated candidate is
// unseated, and once rotation returns the operator's share follows the operator's address.
#[test]
fn a_refused_installation_keeps_the_pair_but_ends_the_turns_and_the_seat_as_on_chain() {
    let mut h = rotating();
    let seated_at = h.ts + REGISTRY_NOTICE_MS;
    let incumbent = RegistryElection {
        epoch: 1,
        candidate: INCUMBENT,
        admin_key: operator().address,
        admin_pq_key_id: None,
        effective_at: seated_at,
        block: h.log.len() as u64,
        chain_ref: "0xelect:1".into(),
        release: None,
        input: None,
    };
    assert!(matches!(h.cmd(Command::ElectOperator(incumbent)).last(), Some(Event::OperatorElected { .. })));
    h.advance_to(seated_at);
    finalised(&mut h, seated_at);
    h.cmd(Command::Tick);
    assert_eq!(h.engine.operator_candidate(), Some(INCUMBENT));
    let set_at = adopt_set(&mut h);
    let turn = (0..).find(|turn| boundary(*turn).unwrap() > set_at + DAY_MS).unwrap();
    h.advance_to(set_at - 60_000);
    assert!(matches!(assign(&mut h, turn, FIRST_SEED).last(), Some(Event::TurnAssigned { .. })));
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V108 });

    let switch = |h: &mut Harness, enabled: bool| {
        let (block, chain_ref) = (h.log.len() as u64, format!("0xswitch:{}", h.log.len()));
        h.cmd(Command::SwitchRotation { enabled, election_cancelled: false, block, chain_ref, input: None })
    };
    assert!(matches!(switch(&mut h, false).last(), Some(Event::RotationSwitched { .. })));
    let block = h.log.len() as u64;
    let installation = RegistryInstallation {
        candidate: candidate(SECOND_SEED),
        admin_key: key(SECOND_SEED),
        admin_pq_key_id: None,
        block,
        chain_ref: "0xinstall:2".into(),
        release: None,
        input: None,
    };
    assert!(matches!(h.cmd(Command::InstallOperator(installation)).last(), Some(Event::OperatorInstalled { .. })));
    assert!(h.engine.daily_turns().assigned.is_empty() && h.engine.daily_turns().in_effect.is_none());
    assert_eq!(h.engine.operator_candidate(), None);
    h.advance(NOTICE_MS);
    let events = h.cmd(Command::Tick);
    assert!(events.iter().any(|event| matches!(event, Event::InstallationRefused { .. })), "{events:?}");
    kept(&mut h);

    assert!(matches!(switch(&mut h, true).last(), Some(Event::RotationSwitched { .. })));
    let before = (served(&h, operator().address), served(&h, INCUMBENT));
    h.advance(60_000);
    h.cmd(Command::Tick);
    assert!(served(&h, operator().address) > before.0, "the share follows the operator's address");
    assert_eq!(served(&h, INCUMBENT), before.1, "the unseated candidate serves no more");
}

// From `V108` the incumbent whose own turn is in effect keeps the office when the next turn, naming another member, is
// refused, so no day's share is lost; and when its own later turn and another member's after it come due at one
// command, its own applies and the other is refused.
#[test]
fn a_refused_turn_leaves_the_incumbent_in_office_and_its_own_earlier_due_turn_applies() {
    let mut h = rotating();
    let set_at = adopt_set(&mut h);
    let first = (0..).find(|turn| boundary(*turn).unwrap() > set_at + DAY_MS).unwrap();
    h.advance_to(set_at - 60_000);
    for (turn, seed) in
        [(first, OPERATOR_SEED), (first + 1, FIRST_SEED), (first + 2, OPERATOR_SEED), (first + 3, SECOND_SEED)]
    {
        assert!(matches!(assign(&mut h, turn, seed).last(), Some(Event::TurnAssigned { .. })));
    }
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V108 });
    h.advance_to(boundary(first).unwrap());
    h.cmd(Command::Tick);
    let taken = h.cmd(Command::TurnTaken { turn: first, release: alloy_primitives::B256::repeat_byte(1) });
    assert!(matches!(taken.last(), Some(Event::TurnTaken { .. })), "{taken:?}");

    h.advance_to(boundary(first + 1).unwrap());
    let events = h.cmd(Command::Tick);
    assert!(
        events.iter().any(|event| matches!(event, Event::TurnRefused { turn, .. } if *turn == first + 1)),
        "{events:?}"
    );
    let before = served(&h, candidate(OPERATOR_SEED));
    h.advance(60_000);
    h.cmd(Command::Tick);
    assert!(served(&h, candidate(OPERATOR_SEED)) > before, "the incumbent serves on past its turn's end");

    h.advance_to(boundary(first + 3).unwrap());
    let events = h.cmd(Command::Tick);
    assert!(
        events.iter().any(|event| matches!(event, Event::TurnRefused { turn, .. } if *turn == first + 3)),
        "{events:?}"
    );
    assert_eq!(h.engine.daily_turns().in_effect.map(|turn| turn.turn), Some(first + 2));
    kept(&mut h);
}

// From `V108` turns due at one command are each taken in turn order, as each would have been at its own boundary: each
// naming another member is refused with its own event, its set kept for its promotion, and one naming the operator's
// own address takes effect.
#[test]
fn turns_due_together_are_each_refused_or_take_effect_in_turn_order() {
    let mut h = rotating();
    let set_at = adopt_set(&mut h);
    let first = (0..).find(|turn| boundary(*turn).unwrap() > set_at + DAY_MS).unwrap();
    h.advance_to(set_at - 60_000);
    let seeds = [(first, FIRST_SEED), (first + 1, SECOND_SEED), (first + 2, FIRST_SEED), (first + 3, OPERATOR_SEED)];
    for (turn, seed) in seeds {
        assert!(matches!(assign(&mut h, turn, seed).last(), Some(Event::TurnAssigned { .. })));
    }
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V108 });
    let refused = |events: Vec<Event>| -> Vec<(u64, AccountId)> {
        let refusal = |event: Event| match event {
            Event::TurnRefused { turn, admin_key, reason, .. } if reason == REASON => Some((turn, admin_key)),
            _ => None,
        };
        events.into_iter().filter_map(refusal).collect()
    };

    // A gap in sequencing spans two boundaries: both turns, naming other members, are refused, the earlier first.
    h.advance_to(boundary(first + 1).unwrap());
    assert_eq!(refused(h.cmd(Command::Tick)), [(first, key(FIRST_SEED)), (first + 1, key(SECOND_SEED))]);
    assert_eq!(h.engine.daily_turns().refused.keys().copied().collect::<Vec<_>>(), [first, first + 1]);
    assert_eq!(h.engine.daily_turns().in_effect, None);
    kept(&mut h);

    // Another member's turn, then the operator's own: the first is refused, and the second takes effect.
    h.advance_to(boundary(first + 3).unwrap());
    assert_eq!(refused(h.cmd(Command::Tick)), [(first + 2, key(FIRST_SEED))]);
    assert_eq!(h.engine.daily_turns().in_effect.map(|turn| turn.turn), Some(first + 3));
    assert!(h.engine.daily_turns().assigned.is_empty() && h.engine.daily_turns().refused.is_empty());
    kept(&mut h);
}

// A command's stamp may refuse a waiting election naming another address while the latest election due names the key
// in effect, so no key is due to move: `Engine::handover_refusal_may_be_due` still says a refusal may come.
#[test]
fn a_waiting_elections_refusal_may_be_due_though_no_key_is() {
    let mut h = rotating();
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V108 });
    let first_at = h.ts + REGISTRY_NOTICE_MS;
    elect(&mut h, 1, FIRST_SEED, first_at);
    elect(&mut h, 2, OPERATOR_SEED, first_at + 60_000);
    h.advance_to(first_at + 60_000);
    finalised(&mut h, first_at + 60_000);
    assert_eq!(h.engine.due_key(h.ts), None, "the latest election due names the key in effect");
    assert!(h.engine.handover_refusal_may_be_due(h.ts));
    let events = h.cmd(Command::Tick);
    let refused: Vec<Event> =
        events.into_iter().filter(|event| matches!(event, Event::ElectionRefused { .. })).collect();
    assert_eq!(refused, [refusal(1, FIRST_SEED)]);
    assert!(!h.engine.handover_refusal_may_be_due(h.ts), "nothing is left to refuse");
}

#[test]
fn a_turn_assigned_before_the_activation_is_refused_at_its_boundary() {
    let mut h = rotating();
    let set_at = adopt_set(&mut h);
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

#[test]
fn before_the_activation_a_turn_naming_another_address_moves_the_key_without_the_recorded_id() {
    let mut h = rotating();
    let set_at = adopt_set(&mut h);
    let turn = (0..).find(|turn| boundary(*turn).unwrap() > set_at + DAY_MS).unwrap();
    h.advance_to(set_at - 60_000);
    assert!(matches!(assign(&mut h, turn, FIRST_SEED).last(), Some(Event::TurnAssigned { .. })));
    // The id is recorded, but `V108` is not active, as when its activation is refused after the id.
    h.admin(crate::set_pq(harness_pq_public().key_id()));
    h.advance_to(boundary(turn).unwrap());
    let events = h.cmd(Command::Tick);
    assert!(!events.iter().any(|event| matches!(event, Event::TurnRefused { .. })), "{events:?}");
    let moved = h.engine.operator().map(|operator| (operator.address, operator.pq_key_id));
    assert_eq!(moved, Some((key(FIRST_SEED), None)));
}

// ── Helpers ──

/// A staking harness at `V107` with rotation on and no set, so the operator activates the next version itself.
pub(crate) fn rotating() -> Harness {
    let mut h = Harness::staking(f("1000000"), DAY_MS, 3 * DAY_MS);
    install_expect(&mut h, ceilings());
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V107 });
    let (block, chain_ref) = (h.log.len() as u64, "0xon:0".to_owned());
    h.cmd(Command::SwitchRotation { enabled: true, election_cancelled: false, block, chain_ref, input: None });
    h
}

/// Mirrors two elections, of the candidates and keys the `(epoch, seed)` pairs name, the first waiting behind the
/// second, then reaches both their times in one command, returning its refusals.
fn due_together(h: &mut Harness, [(first, first_seed), (second, second_seed)]: [(u64, u8); 2]) -> Vec<Event> {
    let first_at = h.ts + REGISTRY_NOTICE_MS;
    elect(h, first, first_seed, first_at);
    elect(h, second, second_seed, first_at + 60_000);
    h.advance_to(first_at + 60_000);
    finalised(h, first_at + 60_000);
    h.cmd(Command::Tick).into_iter().filter(|event| matches!(event, Event::ElectionRefused { .. })).collect()
}

/// The refusal of the election at `epoch` of the candidate and key `seed` names.
fn refusal(epoch: u64, seed: u8) -> Event {
    Event::ElectionRefused { epoch, candidate: candidate(seed), admin_key: key(seed), reason: REASON.into() }
}

/// Adopts set 1, of the members `OPERATOR_SEED`, the harness operator's key, `FIRST_SEED` and `SECOND_SEED` name, in effect a notice and a minute on, and returns
/// when.
fn adopt_set(h: &mut Harness) -> Millis {
    let members = [OPERATOR_SEED, FIRST_SEED, SECOND_SEED]
        .into_iter()
        .map(|seed| SetMember {
            candidate: candidate(seed),
            admin_key: key(seed),
            admin_pq_key_id: None,
            weight: TokenUnits(50),
        })
        .collect();
    let set_at = h.ts + NOTICE_MS + 60_000;
    let (block, chain_ref, effective_at, input) = (h.log.len() as u64, "0xset:1".to_owned(), set_at, None);
    let set = RegistryRotationSet { set: 1, epoch: 1, effective_at, quorum: true, members, block, chain_ref, input };
    assert!(matches!(h.cmd(Command::AdoptRotationSet(set)).last(), Some(Event::RotationSetAdopted { .. })));
    set_at
}

/// The time `account` has served in office in the open staking epoch, and past its end for later closes.
fn served(h: &Harness, account: AccountId) -> Millis {
    let office = h.engine.staking().and_then(|staking| staking.office.as_ref()).expect("time in office counts");
    let later: Millis =
        office.later.iter().filter(|stint| stint.account == account).map(|stint| stint.to - stint.from).sum();
    office.served.get(&account).copied().unwrap_or(0) + later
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
    let election = RegistryElection {
        epoch,
        candidate: candidate(seed),
        admin_key: key(seed),
        admin_pq_key_id: None,
        effective_at,
        block,
        chain_ref,
        release: None,
        input: None,
    };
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
        release: None,
        generation: None,
        input: None,
    };
    h.cmd(Command::AssignTurn(assignment))
}

/// The staking mirror completes a chunk whose last block is stamped `time` on chain.
pub(crate) fn finalised(h: &mut Harness, time: Millis) -> Vec<Event> {
    let block = h.log.len() as u64;
    h.cmd(Command::StakingProgress {
        block,
        block_hash: alloy_primitives::B256::repeat_byte(9),
        block_time: Some(time),
        named_turn: None,
    })
}

/// The outcome of a reduce-only change in BTC signed by the key from `seed`, with the harness's ML-DSA-65 key.
pub(crate) fn signed_by(h: &mut Harness, seed: u8) -> Option<Event> {
    h.operate_as(seed, AdminCommand::SetReduceOnly { market: Some(BTC), reduce_only: true }).pop()
}

pub(crate) fn key(seed: u8) -> AccountId {
    Client::new(seed).account
}

pub(crate) fn candidate(seed: u8) -> AccountId {
    AccountId([seed; 20])
}
