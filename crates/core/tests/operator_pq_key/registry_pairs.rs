//! From `V111`, the registry's admin keys are pairs: an election, an installation and each rotation set member name
//! the ML-DSA-65 key id beside the address, a turn takes the id its set named for its member, and the operator in
//! effect follows the pair. A set naming one id twice, or a zero id, is refused. Before `V111` a mirror's id is set
//! aside, and `V108` refuses the address alone once the operator's id is recorded.

use engine_core::auth::Operator;
use engine_core::command::{AdminCommand, Command};
use engine_core::eip712::B256;
use engine_core::election::{RegistryElection, RegistryInstallation};
use engine_core::emissions::TokenUnits;
use engine_core::event::Event;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::turns::{RegistryRotationSet, RegistryTurn, SetMember, TurnReason, boundary};
use engine_core::types::Millis;

use crate::common::{BTC, Client, Harness, OPERATOR_SEED, harness_pq_public, pq_public};
use crate::handovers::{DAY_MS, REASON, REGISTRY_NOTICE_MS, candidate, finalised, key, rotating, signed_by};

/// The seeds of the admin keys the handovers name, each the seed of both halves of its pair.
const FIRST_SEED: u8 = 0x71;
const SECOND_SEED: u8 = 0x72;

#[test]
fn an_elected_pair_signs_from_its_effective_time_and_the_pair_before_it_is_refused() {
    let mut h = rotating_at(ProtocolVersion::V111);
    let before = h.engine.operator().copied().expect("an operator");
    let at = h.ts + REGISTRY_NOTICE_MS;
    let events = elect(&mut h, 1, FIRST_SEED, Some(pq_id(FIRST_SEED)), at);
    assert!(
        matches!(events.last(), Some(Event::OperatorElected { admin_pq_key_id: Some(id), .. }) if *id == pq_id(FIRST_SEED)),
        "{events:?}"
    );
    // Before its time the pair in effect signs and the elected one does not.
    assert!(matches!(signed_by_pair(&mut h, FIRST_SEED, FIRST_SEED), Some(Event::AdminRejected { .. })));
    assert_eq!(signed_by(&mut h, OPERATOR_SEED), Some(Event::AdminApplied));

    h.advance_to(at);
    finalised(&mut h, at);
    h.cmd(Command::Tick);
    let pair = Operator { address: key(FIRST_SEED), pq_key_id: Some(pq_id(FIRST_SEED)), ..before };
    assert_eq!(h.engine.operator().copied(), Some(pair));
    assert_eq!(h.engine.operator_candidate(), Some(candidate(FIRST_SEED)));
    assert_eq!(signed_by_pair(&mut h, FIRST_SEED, FIRST_SEED), Some(Event::AdminApplied));
    // The pair before it, and the elected address with another ML-DSA-65 key, sign nothing.
    assert!(matches!(signed_by(&mut h, OPERATOR_SEED), Some(Event::AdminRejected { .. })));
    assert!(matches!(signed_by_pair(&mut h, FIRST_SEED, SECOND_SEED), Some(Event::AdminRejected { .. })));
}

#[test]
fn an_election_naming_the_address_in_effect_with_another_ml_dsa_key_moves_that_half_alone() {
    let mut h = rotating_at(ProtocolVersion::V111);
    let at = h.ts + REGISTRY_NOTICE_MS;
    elect(&mut h, 1, OPERATOR_SEED, Some(pq_id(FIRST_SEED)), at);
    let rotation = h.engine.operator_bounds().rotation.expect("a handover of the ML-DSA-65 half waits");
    assert_eq!((rotation.address, rotation.pq_key_id), (key(OPERATOR_SEED), Some(pq_id(FIRST_SEED))));
    h.advance_to(at);
    finalised(&mut h, at);
    h.cmd(Command::Tick);
    let operator = h.engine.operator().copied().expect("an operator");
    assert_eq!((operator.address, operator.pq_key_id), (key(OPERATOR_SEED), Some(pq_id(FIRST_SEED))));
    assert_eq!(signed_by_pair(&mut h, OPERATOR_SEED, FIRST_SEED), Some(Event::AdminApplied));
    assert!(matches!(signed_by(&mut h, OPERATOR_SEED), Some(Event::AdminRejected { .. })));

    // An election naming the pair in effect hands nothing over.
    let at = h.ts + REGISTRY_NOTICE_MS;
    elect(&mut h, 2, OPERATOR_SEED, Some(pq_id(FIRST_SEED)), at);
    assert_eq!(h.engine.operator_bounds().rotation, None);
}

#[test]
fn an_installation_hands_over_its_pair_when_it_comes_due() {
    let mut h = rotating_at(ProtocolVersion::V111);
    let (block, chain_ref) = (h.log.len() as u64, "0xoff".to_owned());
    h.cmd(Command::SwitchRotation { enabled: false, election_cancelled: false, block, chain_ref, input: None });
    let before = h.engine.operator().copied().expect("an operator");
    let events = install(&mut h, SECOND_SEED, Some(pq_id(SECOND_SEED)));
    assert!(
        matches!(events.last(), Some(Event::OperatorInstalled { admin_pq_key_id: Some(id), .. }) if *id == pq_id(SECOND_SEED)),
        "{events:?}"
    );
    h.advance(NOTICE_MS);
    let events = h.cmd(Command::Tick);
    assert!(!events.iter().any(|event| matches!(event, Event::InstallationRefused { .. })), "{events:?}");
    let pair = Operator { address: key(SECOND_SEED), pq_key_id: Some(pq_id(SECOND_SEED)), ..before };
    assert_eq!(h.engine.operator().copied(), Some(pair));
    assert_eq!(signed_by_pair(&mut h, SECOND_SEED, SECOND_SEED), Some(Event::AdminApplied));
    assert!(matches!(signed_by(&mut h, OPERATOR_SEED), Some(Event::AdminRejected { .. })));
}

#[test]
fn a_turn_takes_the_ml_dsa_key_id_its_set_named_and_its_pair_signs_from_its_boundary() {
    let mut h = rotating_at(ProtocolVersion::V111);
    let before = h.engine.operator().copied().expect("an operator");
    adopt(&mut h, 1, &[(OPERATOR_SEED, Some(harness_pq_public().key_id())), (FIRST_SEED, Some(pq_id(FIRST_SEED)))]);
    let turn = later_turn(&h);
    let begins = boundary(turn).expect("in range");
    // The turn names its member's address alone; the id beside it is the one its set named.
    let events = assign(&mut h, turn, 1, FIRST_SEED);
    assert!(
        matches!(events.last(), Some(Event::TurnAssigned { admin_pq_key_id: Some(id), .. }) if *id == pq_id(FIRST_SEED)),
        "{events:?}"
    );
    assert_eq!(h.engine.daily_turns().assigned[&turn].admin_pq_key_id, Some(pq_id(FIRST_SEED)));
    h.advance_to(begins);
    // At the boundary, before any command applies the handover, the pair `/v1/admin` admits beside the one in
    // effect is the turn's.
    let pair = Operator { address: key(FIRST_SEED), pq_key_id: Some(pq_id(FIRST_SEED)), ..before };
    assert_eq!(h.engine.due_operator(h.ts), Some(pair), "the turn's pair is due from its boundary");
    let events = h.cmd(Command::Tick);
    assert!(!events.iter().any(|event| matches!(event, Event::TurnRefused { .. })), "{events:?}");
    assert_eq!(h.engine.operator().copied(), Some(pair));
    assert_eq!(signed_by_pair(&mut h, FIRST_SEED, FIRST_SEED), Some(Event::AdminApplied));
    assert!(matches!(signed_by(&mut h, OPERATOR_SEED), Some(Event::AdminRejected { .. })));
}

#[test]
fn turns_due_together_hand_over_each_pair_in_turn_order() {
    // From `V114` the schedule's sets, assignments and refused turns have leaves of their own, kept as a rebuild keeps them.
    for version in [ProtocolVersion::V111, ProtocolVersion::LATEST] {
        let mut h = rotating_at(version);
        h.fresh_roots = version == ProtocolVersion::LATEST;
        let members =
            [(OPERATOR_SEED, None), (FIRST_SEED, Some(pq_id(FIRST_SEED))), (SECOND_SEED, Some(pq_id(SECOND_SEED)))];
        adopt(&mut h, 1, &members);
        let first = later_turn(&h);
        assign(&mut h, first, 1, FIRST_SEED);
        assign(&mut h, first + 1, 1, SECOND_SEED);
        h.advance_to(boundary(first + 1).expect("in range"));
        let rotations = h.engine.operator_bounds().rotations;
        h.cmd(Command::Tick);
        let operator = h.engine.operator().copied().expect("an operator");
        assert_eq!((operator.address, operator.pq_key_id), (key(SECOND_SEED), Some(pq_id(SECOND_SEED))));
        assert_eq!(h.engine.operator_bounds().rotations, rotations + 2, "each turn's pair handed over in turn");
        assert_eq!(h.engine.daily_turns().in_effect.map(|in_effect| in_effect.turn), Some(first + 1));
        assert_eq!(signed_by_pair(&mut h, SECOND_SEED, SECOND_SEED), Some(Event::AdminApplied));
    }
}

#[test]
fn a_turn_naming_the_operators_own_address_alone_keeps_the_pair_and_one_naming_another_is_refused() {
    // From `V114` the schedule's sets, assignments and refused turns have leaves of their own, kept as a rebuild keeps them.
    for version in [ProtocolVersion::V111, ProtocolVersion::LATEST] {
        let mut h = rotating_at(version);
        h.fresh_roots = version == ProtocolVersion::LATEST;
        // A set naming no ML-DSA-65 key id, as one mirrored before `V111` does.
        adopt(&mut h, 1, &[(OPERATOR_SEED, None), (FIRST_SEED, None)]);
        let own = later_turn(&h);
        assign(&mut h, own, 1, OPERATOR_SEED);
        assign(&mut h, own + 1, 1, FIRST_SEED);
        h.advance_to(boundary(own + 1).expect("in range"));
        let events = h.cmd(Command::Tick);
        let refused =
            events.iter().filter(|event| matches!(event, Event::TurnRefused { reason, .. } if reason == REASON));
        assert_eq!(refused.count(), 1, "{events:?}");
        assert_eq!(h.engine.daily_turns().in_effect.map(|in_effect| in_effect.turn), Some(own));
        assert_eq!(signed_by(&mut h, OPERATOR_SEED), Some(Event::AdminApplied));
    }
}

#[test]
fn a_set_naming_one_ml_dsa_key_twice_or_a_zero_one_is_refused() {
    let mut h = rotating_at(ProtocolVersion::V111);
    let twice = [(OPERATOR_SEED, Some(pq_id(FIRST_SEED))), (FIRST_SEED, Some(pq_id(FIRST_SEED)))];
    let zero = [(OPERATOR_SEED, Some(B256::ZERO)), (FIRST_SEED, Some(pq_id(FIRST_SEED)))];
    for (members, chain_ref) in [(&twice[..], "0xset:twice"), (&zero[..], "0xset:zero")] {
        let events = h.cmd(adoption(&h, 1, members, chain_ref));
        assert!(matches!(&events[..], [Event::ElectionRejected { .. }]), "{events:?}");
        assert!(!h.engine.is_staking_credited(chain_ref));
    }
    // Absent ids, as a set mirrored before `V111` names, are not a repeat.
    let events = h.cmd(adoption(&h, 1, &[(OPERATOR_SEED, None), (FIRST_SEED, None)], "0xset:absent"));
    assert!(matches!(events.last(), Some(Event::RotationSetAdopted { .. })), "{events:?}");
}

#[test]
fn an_election_or_installation_naming_a_zero_ml_dsa_key_is_refused() {
    let mut h = rotating_at(ProtocolVersion::V111);
    let at = h.ts + REGISTRY_NOTICE_MS;
    let events = elect(&mut h, 1, FIRST_SEED, Some(B256::ZERO), at);
    assert!(matches!(&events[..], [Event::ElectionRejected { .. }]), "{events:?}");
    let (block, chain_ref) = (h.log.len() as u64, "0xoff".to_owned());
    h.cmd(Command::SwitchRotation { enabled: false, election_cancelled: false, block, chain_ref, input: None });
    let events = install(&mut h, FIRST_SEED, Some(B256::ZERO));
    assert!(matches!(&events[..], [Event::ElectionRejected { .. }]), "{events:?}");
}

#[test]
fn a_members_notice_carries_only_across_sets_naming_it_with_the_same_pair() {
    let mut h = rotating_at(ProtocolVersion::V111);
    adopt(&mut h, 1, &[(OPERATOR_SEED, None), (FIRST_SEED, Some(pq_id(FIRST_SEED)))]);
    let first_logged = h.ts;
    h.advance(DAY_MS);
    // The same pair keeps the notice the first set gave it; another ML-DSA-65 key under the same address restarts it.
    adopt(&mut h, 2, &[(OPERATOR_SEED, None), (FIRST_SEED, Some(pq_id(FIRST_SEED)))]);
    assert_eq!(h.engine.daily_turns().sets[&2].noticed.get(&candidate(FIRST_SEED)), Some(&first_logged));
    h.advance(DAY_MS);
    adopt(&mut h, 3, &[(OPERATOR_SEED, None), (FIRST_SEED, Some(pq_id(SECOND_SEED)))]);
    assert_eq!(h.engine.daily_turns().sets[&3].noticed.get(&candidate(FIRST_SEED)), None);
}

#[test]
fn before_v111_a_mirrors_ml_dsa_key_id_is_set_aside_and_the_address_alone_is_refused_when_due() {
    let mut h = rotating_at(ProtocolVersion::V110);
    let at = h.ts + REGISTRY_NOTICE_MS;
    let events = elect(&mut h, 1, FIRST_SEED, Some(pq_id(FIRST_SEED)), at);
    assert!(
        matches!(events.last(), Some(Event::OperatorElected { admin_pq_key_id: None, .. })),
        "the id is set aside: {events:?}"
    );
    assert_eq!(h.engine.operator_election().last.and_then(|last| last.admin_pq_key_id), None);
    adopt(&mut h, 1, &[(OPERATOR_SEED, Some(harness_pq_public().key_id())), (FIRST_SEED, Some(pq_id(FIRST_SEED)))]);
    assert!(h.engine.daily_turns().sets[&1].members.iter().all(|member| member.admin_pq_key_id.is_none()));

    h.advance_to(at);
    finalised(&mut h, at);
    assert_eq!(h.engine.due_operator(h.ts), None, "an address alone is refused when due, so it signs nothing");
    let events = h.cmd(Command::Tick);
    assert!(events.iter().any(|event| matches!(event, Event::ElectionRefused { .. })), "{events:?}");
    let operator = h.engine.operator().copied().expect("an operator");
    assert_eq!((operator.address, operator.pq_key_id), (key(OPERATOR_SEED), Some(harness_pq_public().key_id())));
}

#[test]
fn waiting_elections_due_together_refuse_an_address_alone_and_hand_over_the_last_pair() {
    // The first election is mirrored before `V111`, so it names an address alone; the second, after it, a pair. The
    // second is mirrored before the first takes effect, so it waits behind it (`V88`), and both come due together.
    let mut h = rotating_at(ProtocolVersion::V110);
    let first_at = h.ts + REGISTRY_NOTICE_MS;
    elect(&mut h, 1, FIRST_SEED, Some(pq_id(FIRST_SEED)), first_at);
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V111 });
    elect(&mut h, 2, SECOND_SEED, Some(pq_id(SECOND_SEED)), first_at + 60_000);
    assert_eq!(h.engine.operator_election().waiting.len(), 1);
    h.advance_to(first_at + 60_000);
    finalised(&mut h, first_at + 60_000);
    // Before any command takes them in turn, the pair due is the last election's, which the walk hands over after
    // refusing the first's address alone.
    let due = h.engine.due_operator(h.ts).expect("the last election's pair is due");
    assert_eq!((due.address, due.pq_key_id), (key(SECOND_SEED), Some(pq_id(SECOND_SEED))));
    let events = h.cmd(Command::Tick);
    let refused: Vec<&Event> =
        events.iter().filter(|event| matches!(event, Event::ElectionRefused { epoch: 1, .. })).collect();
    assert_eq!(refused.len(), 1, "{events:?}");
    assert!(!events.iter().any(|event| matches!(event, Event::ElectionRefused { epoch: 2, .. })), "{events:?}");
    let operator = h.engine.operator().copied().expect("an operator");
    assert_eq!((operator.address, operator.pq_key_id), (key(SECOND_SEED), Some(pq_id(SECOND_SEED))));
    assert_eq!(h.engine.operator_candidate(), Some(candidate(SECOND_SEED)));
    assert_eq!(h.engine.due_operator(h.ts), None, "nothing more is due");
    // Unit by unit, the refusal is emitted as its election is read, and the seat skips the refused one.
    let stepped = crate::common::micro::replay_both_ways(&h.log);
    let begins = stepped.iter().map(|command| command.units_in(engine_core::machine::Phase::Begin)).max();
    assert!(begins > Some(2), "the command reads each due election in a unit of its own: {begins:?}");
}

#[test]
fn waiting_elections_due_together_name_the_pair_the_walk_leaves_when_the_last_names_an_address_alone() {
    // The first election names a pair and the second, waiting behind it, an address alone: the walk hands over the
    // first's pair and refuses the second, so the pair due before any command is the first's, not the last's.
    let mut h = rotating_at(ProtocolVersion::V111);
    let first_at = h.ts + REGISTRY_NOTICE_MS;
    elect(&mut h, 1, FIRST_SEED, Some(pq_id(FIRST_SEED)), first_at);
    elect(&mut h, 2, SECOND_SEED, None, first_at + 60_000);
    assert_eq!(h.engine.operator_election().waiting.len(), 1);
    h.advance_to(first_at + 60_000);
    finalised(&mut h, first_at + 60_000);
    let due = h.engine.due_operator(h.ts).expect("the first election's pair is due");
    assert_eq!((due.address, due.pq_key_id), (key(FIRST_SEED), Some(pq_id(FIRST_SEED))));
    let events = h.cmd(Command::Tick);
    assert!(events.iter().any(|event| matches!(event, Event::ElectionRefused { epoch: 2, .. })), "{events:?}");
    let operator = h.engine.operator().copied().expect("an operator");
    assert_eq!((operator.address, operator.pq_key_id), (key(FIRST_SEED), Some(pq_id(FIRST_SEED))));
}

#[test]
fn waiting_elections_due_together_walk_with_the_horizon_guard_open_and_a_walk_that_drops_it_is_refused() {
    use crate::common::micro::{at_phase, copy, replay_both_ways};
    use engine_core::command::Sequenced;
    use engine_core::machine::{CommandInput, Continuation, Phase, StepError};
    // Under the latest version the guard opens at `Begin`'s first unit, which takes the first election of the walk.
    let mut h = rotating_at(ProtocolVersion::LATEST);
    let first_at = h.ts + REGISTRY_NOTICE_MS;
    elect(&mut h, 1, FIRST_SEED, Some(pq_id(FIRST_SEED)), first_at);
    elect(&mut h, 2, SECOND_SEED, Some(pq_id(SECOND_SEED)), first_at + 60_000);
    assert_eq!(h.engine.operator_election().waiting.len(), 1);
    h.advance_to(first_at + 60_000);
    finalised(&mut h, first_at + 60_000);
    let mut engine = copy(&h.engine);
    let input = CommandInput::new(Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: Command::Tick }, None);
    let begin = at_phase(&mut engine, &input, Phase::Begin);
    let (honest, _) = engine.step(begin, &input).expect("the first unit of Begin");
    let mut encoded: serde_json::Value = serde_json::from_slice(&honest.encode()).expect("it encodes as JSON");
    assert!(encoded["program"]["locals"]["elections"].is_object(), "the walk is under way: {encoded}");
    // The walk's later units do not open the guard again, so a walk with none is one no honest unit leaves.
    assert!(encoded.as_object_mut().expect("an object").remove("guard").is_some_and(|guard| guard.is_object()));
    let unguarded = Continuation::decode(&serde_json::to_vec(&encoded).expect("JSON encodes")).expect("it decodes");
    let refused = engine.step(unguarded, &input).map(|(_, report)| report);
    assert_eq!(refused, Err(StepError::Malformed), "a walk with its guard dropped is refused");
    engine.step(honest, &input).expect("the walk the first unit left");
    // Whole and unit by unit, each election in a unit of its own with the guard open, to the second's pair.
    h.cmd(Command::Tick);
    let operator = h.engine.operator().copied().expect("an operator");
    assert_eq!((operator.address, operator.pq_key_id), (key(SECOND_SEED), Some(pq_id(SECOND_SEED))));
    let stepped = replay_both_ways(&h.log);
    let begins = stepped.last().expect("the Tick").units_in(Phase::Begin);
    assert!(begins > 2, "the command reads each due election in a unit of its own: {begins}");
}

#[test]
fn a_reading_whose_pair_drops_its_ml_dsa_key_id_is_refused() {
    use crate::common::micro::{at_phase, copy, with_walk};
    use engine_core::command::Sequenced;
    use engine_core::machine::{CommandInput, Phase, StepError};
    let mut h = rotating_at(ProtocolVersion::V111);
    let first_at = h.ts + REGISTRY_NOTICE_MS;
    elect(&mut h, 1, FIRST_SEED, Some(pq_id(FIRST_SEED)), first_at);
    elect(&mut h, 2, SECOND_SEED, None, first_at + 60_000);
    h.advance_to(first_at + 60_000);
    finalised(&mut h, first_at + 60_000);
    let mut engine = copy(&h.engine);
    let input = CommandInput::new(Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: Command::Tick }, None);
    let begin = at_phase(&mut engine, &input, Phase::Begin);
    // The first unit reads the first election, whose pair the reading now holds.
    let (honest, _) = engine.step(begin, &input).expect("the first unit of Begin");
    let encoded: serde_json::Value = serde_json::from_slice(&honest.encode()).expect("it encodes as JSON");
    let mut walk = encoded["program"]["locals"]["elections"].clone();
    assert_eq!(walk["read"]["pair"][1], serde_json::json!(pq_id(FIRST_SEED)), "{walk}");
    walk["read"]["pair"][1] = serde_json::Value::Null;
    let refused = engine.step(with_walk(&honest, "elections", &walk), &input).map(|(_, report)| report);
    assert_eq!(refused, Err(StepError::Malformed), "a pair with no ML-DSA-65 key id once an address alone is refused");
    engine.step(honest, &input).expect("the reading the first unit left");
}

// ── Helpers ──

/// `rotating`, then `version`, with the harness key's id recorded.
fn rotating_at(version: ProtocolVersion) -> Harness {
    let mut h = rotating();
    h.admin(AdminCommand::ActivateProtocol { version });
    assert_eq!(h.engine.protocol_version(), version);
    h
}

/// The PQ key id of the ML-DSA-65 key from `seed`.
fn pq_id(seed: u8) -> B256 {
    pq_public(seed).key_id()
}

/// Mirrors the registry's election at `epoch` of the candidate `seed` names, under its key paired with `pq_key_id`,
/// in effect on chain at `effective_at`.
fn elect(h: &mut Harness, epoch: u64, seed: u8, pq_key_id: Option<B256>, effective_at: Millis) -> Vec<Event> {
    let (block, chain_ref) = (h.log.len() as u64, format!("0xelect:{epoch}"));
    let election = RegistryElection {
        epoch,
        candidate: candidate(seed),
        admin_key: key(seed),
        admin_pq_key_id: pq_key_id,
        effective_at,
        block,
        chain_ref,
        release: None,
        input: None,
    };
    h.cmd(Command::ElectOperator(election))
}

/// Mirrors the timelock's installation of the candidate `seed` names, under its key paired with `pq_key_id`.
fn install(h: &mut Harness, seed: u8, pq_key_id: Option<B256>) -> Vec<Event> {
    let (block, chain_ref) = (h.log.len() as u64, format!("0xinstall:{seed}"));
    let installation = RegistryInstallation {
        candidate: candidate(seed),
        admin_key: key(seed),
        admin_pq_key_id: pq_key_id,
        block,
        chain_ref,
        release: None,
        input: None,
    };
    h.cmd(Command::InstallOperator(installation))
}

/// The adoption of set `set`, naming each `(seed, pq_key_id)` member's candidate and key with that id, in effect a
/// notice and a minute on.
fn adoption(h: &Harness, set: u32, members: &[(u8, Option<B256>)], chain_ref: &str) -> Command {
    let members = members
        .iter()
        .map(|&(seed, admin_pq_key_id)| SetMember {
            candidate: candidate(seed),
            admin_key: key(seed),
            admin_pq_key_id,
            weight: TokenUnits(50),
        })
        .collect();
    let effective_at = h.ts + NOTICE_MS + 60_000;
    let (block, chain_ref) = (h.log.len() as u64, chain_ref.to_owned());
    Command::AdoptRotationSet(RegistryRotationSet {
        set,
        epoch: u64::from(set),
        effective_at,
        quorum: true,
        members,
        block,
        chain_ref,
        input: None,
    })
}

/// Adopts set `set` of `members` (`adoption`), which must apply.
fn adopt(h: &mut Harness, set: u32, members: &[(u8, Option<B256>)]) {
    let events = h.cmd(adoption(h, set, members, &format!("0xset:{set}")));
    assert!(matches!(events.last(), Some(Event::RotationSetAdopted { .. })), "{events:?}");
}

/// A turn whose boundary is past the log's notice of the sets adopted so far.
fn later_turn(h: &Harness) -> u64 {
    (0..).find(|turn| boundary(*turn).expect("in range") > h.ts + NOTICE_MS + DAY_MS).expect("a later turn")
}

/// Mirrors turn `turn` for the member `seed` names, drawn from `set`.
fn assign(h: &mut Harness, turn: u64, set: u32, seed: u8) -> Vec<Event> {
    let (block, chain_ref) = (h.log.len() as u64, format!("0xturn:{turn}"));
    let assignment = RegistryTurn {
        turn,
        set,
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

/// The outcome of a reduce-only change in BTC signed by the key from `seed` with the ML-DSA-65 key from `pq_seed`.
fn signed_by_pair(h: &mut Harness, seed: u8, pq_seed: u8) -> Option<Event> {
    let signer = Client { expires_at: h.ts + 60_000, ..Client::new(seed) };
    let nonce = h.engine.next_request_nonce(signer.account);
    let command = AdminCommand::SetReduceOnly { market: Some(BTC), reduce_only: true };
    h.cmd(signer.admin_paired(nonce, command, pq_seed)).pop()
}
