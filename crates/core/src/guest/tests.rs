use super::*;
use crate::access::AccessDeposit;
use crate::command::Command;
use crate::common::close_spread::{attest, evidence, fund, trade};
use crate::common::witness::{Unit, prove_log};
use crate::common::{BTC, Client, Harness};
use crate::event::Event;
use crate::machine::{Claim, InputCommitment, Phase};
use crate::types::Side;
use crate::witness::{Builder, Outcome};

#[test]
fn an_input_decodes_to_what_was_encoded_and_one_cut_short_does_not_decode() {
    let (witness, input, _) = order_unit();
    let binding = binding(witness.continuation.units());
    let guest = GuestInput::new(binding, &witness, &input);
    let bytes = guest.encode();
    assert_eq!(GuestInput::decode(&bytes), Ok(guest.clone()));
    let unsealed = GuestInput { seal: None, ..guest.clone() };
    assert_eq!(GuestInput::decode(&unsealed.encode()), Ok(unsealed));
    for cut in [10, 100] {
        assert!(matches!(GuestInput::decode(&bytes[..cut]), Err(GuestError::Malformed(_))), "cut at {cut}");
    }
    let mut flagged = guest.encode();
    let flag = 8 + 20 + 20 + 32 + 8 + 3 * 8 + guest.lists[0].len() + guest.lists[1].len() + guest.command.len();
    flagged[flag] = 2;
    assert_eq!(GuestInput::decode(&flagged), Err(GuestError::Malformed("the seal's flag".into())));
}

#[test]
fn the_guest_reaches_the_witness_steps_claim_and_states_the_binding_input_lists_and_weights() {
    let (witness, input, outcome) = order_unit();
    let binding = binding(witness.continuation.units());
    let guest = GuestInput::new(binding, &witness, &input);
    let statement = run(&guest.encode()).expect("an honest step proves");
    assert_eq!(statement.binding, binding);
    assert_eq!(statement.input, input.commitment());
    assert_eq!(statement.pre, witness.claim());
    assert_eq!(statement.post, outcome.claim);
    assert_eq!(statement.lists, [keccak256(&guest.lists[0]), keccak256(&guest.lists[1])]);
    assert_eq!(statement.weights, outcome.weights);
    assert!(statement.weights[0] > 0, "the order's account is listed");
    assert_eq!((statement.halt, statement.malformed), (None, false), "the dispatch leaves the command running");
}

#[test]
fn the_step_that_halts_a_command_states_its_digest() {
    let (witness, input, outcome) = unit_of(|unit| unit.outcome.continuation.halted().is_some());
    let statement = run(&GuestInput::new(binding(witness.continuation.units()), &witness, &input).encode()).unwrap();
    assert_eq!(statement.post, outcome.claim);
    assert!(statement.halt.is_some() && statement.halt == outcome.continuation.halted(), "{statement:?}");
}

#[test]
fn a_step_from_halt_is_the_identity_at_any_index_from_the_halted_units_and_refused_below_them() {
    let (witness, input, outcome) = unit_of(|unit| unit.outcome.continuation.halted().is_some());
    let (seq, halted) = (input.sequenced().seq, outcome.continuation.units());
    let log = order_log();
    let mut inputs = Inputs::new(Selection::At([(seq, halted), (seq, halted + 5)].into()));
    let given: Vec<StepInput> = log
        .iter()
        .flat_map(|sequenced| {
            inputs.command(&CommandInput::new(sequenced.clone(), None), sequenced.seq % 2 == 1, binding(0)).unwrap()
        })
        .collect();
    inputs.finish().expect("both steps past HALT are given");
    assert_eq!(
        given.iter().map(|step| (step.unit, step.kind.as_str())).collect::<Vec<_>>(),
        [(halted, "halted"), (halted + 5, "halted")]
    );
    for step in &given {
        let statement = Statement::decode(&step.statement).unwrap();
        assert_eq!((statement.pre, statement.binding.step), (statement.post, step.unit), "the identity");
        assert_eq!(statement.halt, outcome.continuation.halted());
        assert_eq!(run(&step.input), Ok(statement));
    }
    let mut below = GuestInput::decode(&given[0].input).unwrap();
    below.binding.step = halted - 1;
    assert_eq!(run(&below.encode()), Err(GuestError::StepIndex { step: halted - 1, units: halted }));
    assert!(witness.continuation.halted().is_none(), "the unit before HALT runs");
}

#[test]
fn a_posted_key_no_leaf_is_keyed_by_lists_nothing() {
    let (witness, input, outcome) = order_unit();
    let mut guest = GuestInput::new(binding(witness.continuation.units()), &witness, &input);
    let bogus = [Listed::Key { collection: "bogus".into(), key: "0".into() }];
    let malformed_account = [Listed::Key { collection: "accounts".into(), key: "not an address".into() }];
    for listed in [&bogus[..], &malformed_account[..]] {
        guest.lists[1] = serde_json::to_vec(listed).unwrap();
        let statement = run(&guest.encode()).expect("the honest list proves the step beside the uninterpretable key");
        assert_eq!((statement.post, statement.weights), (outcome.claim, [outcome.weights[0], 0]));
        assert_eq!(statement.lists[1], keccak256(&guest.lists[1]));
    }
}

#[test]
fn a_posted_walked_key_the_unit_does_not_read_is_given_and_any_other_key_lists_nothing() {
    let log = order_log();
    let mut proved = 0;
    prove_log(&log, |unit| {
        let order = matches!(unit.input.sequenced().cmd, Command::AccessOrder { .. });
        if proved > 0 || !order || unit.outcome.report.phase != Phase::Dispatch {
            return;
        }
        let key = |collection: &str, key: String| Listed::Key { collection: collection.into(), key };
        let pending = (*unit.engine.pending_deposits).keys().next().expect("a pending deposit").clone();
        let deposit = key("pending_deposits", serde_json::to_string(&pending).unwrap());
        let credited = (*unit.engine.credited_refs).iter().next().expect("a credited deposit").clone();
        let bystander = Client::new(12).account;
        assert!(!unit.list.contains(&Listed::Account(bystander)), "the order reads no bystander");
        let account = serde_json::to_string(&bystander).unwrap();
        let account_leaf = crate::witness::leaf_key("accounts", &account).expect("an account's leaf");
        // A point lookup, an account's entries, an approval's raw key naming the bystander's account leaf, and a key
        // whose leaf another collection's entries take.
        let others = [
            key("credited_refs", serde_json::to_string(&credited).unwrap()),
            key("accounts", account.clone()),
            key("volumes", account.clone()),
            key("sub_accounts", account.clone()),
            key("request_nonces", account),
            key("withdrawal_approvals", serde_json::to_string(&account_leaf).unwrap()),
            // A held deposit's 8-byte reference, which hashes to a queued withdrawal's leaf.
            key("held_deposits", serde_json::to_string("\0\0\0\0\0\0\0\x05").unwrap()),
        ];
        // The witness an honest side builds for what the guest keeps of the challenger's list.
        let lists = [unit.list.to_vec(), vec![deposit.clone()]];
        let (witness, outcome) = Builder::new(unit.engine)
            .prove(unit.continuation, unit.input, lists, unit.keep.clone())
            .expect("a listed key's entry is given whether or not the unit reads it");
        assert_eq!(outcome.claim, unit.outcome.claim);
        let mut guest = GuestInput::new(binding(witness.continuation.units()), &witness, unit.input);
        let mut posted = vec![deposit];
        posted.extend(others);
        guest.lists[1] = serde_json::to_vec(&posted).unwrap();
        let statement = run(&guest.encode()).expect("no key an honest list cannot name keeps a witness from proving");
        assert_eq!((statement.post, statement.weights), (outcome.claim, outcome.weights));
        assert_eq!(statement.weights[1], 1, "the pending deposit's key alone weighs");
        proved += 1;
    });
    assert_eq!(proved, 1);
}

#[test]
fn a_canonical_command_its_state_cannot_sequence_is_stated_malformed() {
    let (witness, input, _) = unit_of(|unit| unit.outcome.report.phase == Phase::Begin);
    let guest = GuestInput::new(binding(witness.continuation.units()), &witness, &input);
    let earlier = Sequenced { ts: 0, ..input.sequenced().clone() };
    let command = serde_json::to_vec(&earlier).unwrap();
    let mut reseated = reseated(&witness, &command);
    reseated.continuation.ts = 0;
    reseated.claim.continuation = reseated.continuation.hash();
    let posted = GuestInput { command, witness: reseated.encode(), ..guest };
    let statement = run(&posted.encode()).expect("stated");
    assert!(statement.malformed, "a stamp before the state's clock: {statement:?}");
}

#[test]
fn command_or_seal_bytes_that_do_not_hash_to_the_claims_i_are_refused() {
    let (witness, input, _) = order_unit();
    let guest = GuestInput::new(binding(witness.continuation.units()), &witness, &input);
    let spaced = GuestInput { command: [b" ".as_slice(), &guest.command].concat(), ..guest.clone() };
    assert_eq!(run(&spaced.encode()), Err(GuestError::InputMismatch));
    let sealed = GuestInput { seal: Some(b"a seal I names no hash of".to_vec()), ..guest };
    assert_eq!(run(&sealed.encode()), Err(GuestError::InputMismatch));
}

#[test]
fn bytes_i_commits_to_that_are_no_canonical_command_at_the_claims_place_are_stated_malformed() {
    let (witness, input, _) = order_unit();
    let guest = GuestInput::new(binding(witness.continuation.units()), &witness, &input);
    let elsewhere = Sequenced { seq: input.sequenced().seq + 1, ..input.sequenced().clone() };
    let later = Sequenced { ts: input.sequenced().ts + 1, ..input.sequenced().clone() };
    for command in [
        b"not a command".to_vec(),
        [b" ".as_slice(), &guest.command].concat(),
        serde_json::to_vec(&elsewhere).unwrap(),
        serde_json::to_vec(&later).unwrap(),
    ] {
        let reseated = reseated(&witness, &command);
        let posted = GuestInput { command: command.clone(), witness: reseated.encode(), ..guest.clone() };
        let statement = run(&posted.encode()).expect("a malformed command is stated");
        let zero = Claim { root: B256::ZERO, continuation: B256::ZERO };
        assert!(statement.malformed, "{}", String::from_utf8_lossy(&command));
        assert_eq!((statement.post, statement.halt, statement.weights), (zero, None, [0, 0]));
        assert_eq!((statement.input, statement.pre), (InputCommitment::of(&command, None), reseated.claim()));
        assert_eq!(statement.lists, [keccak256(&guest.lists[0]), keccak256(&guest.lists[1])]);
    }
}

#[test]
fn a_list_that_does_not_decode_lists_nothing_and_its_hash_is_of_the_bytes_posted() {
    let (witness, input, outcome) = order_unit();
    let mut guest = GuestInput::new(binding(witness.continuation.units()), &witness, &input);
    guest.lists[1] = b"not a list".to_vec();
    let statement = run(&guest.encode()).expect("the honest list alone proves the step");
    assert_eq!(statement.post, outcome.claim);
    assert_eq!(statement.lists[1], keccak256(b"not a list"));
    assert_eq!(statement.weights, [outcome.weights[0], 0]);
    guest.lists = [Vec::new(), Vec::new()];
    let refused = run(&guest.encode());
    assert!(matches!(refused, Err(GuestError::Witness(_))), "with neither list naming the account: {refused:?}");
}

#[test]
fn a_step_index_other_than_the_units_before_it_is_refused() {
    let (witness, input, _) = order_unit();
    let units = witness.continuation.units();
    for step in [units + 1, units.wrapping_sub(1)] {
        let guest = GuestInput::new(binding(step), &witness, &input);
        assert_eq!(run(&guest.encode()), Err(GuestError::StepIndex { step, units }));
    }
}

#[test]
fn a_command_naming_a_version_past_the_latest_is_stated_malformed_and_a_state_naming_one_is_refused_by_name() {
    let (witness, input, _) = order_unit();
    let guest = GuestInput::new(binding(witness.continuation.units()), &witness, &input);
    let ahead = format!("v{}", version_number(ProtocolVersion::LATEST) + 1);
    let named = |found: &str| Err(GuestError::VersionAhead { found: found.into(), latest: ProtocolVersion::LATEST });
    // The activation's target is the command's version field.
    let activation =
        format!(r#"{{"seq":9,"ts":0,"cmd":{{"type":"admin","action":"activate_protocol","version":"{ahead}"}}}}"#);
    let moved = reseated(&witness, activation.as_bytes());
    let commanded = GuestInput { command: activation.into_bytes(), witness: moved.encode(), ..guest.clone() };
    let statement = run(&commanded.encode()).expect("a command ahead is stated, not refused");
    let zero = Claim { root: B256::ZERO, continuation: B256::ZERO };
    assert!(statement.malformed, "{statement:?}");
    assert_eq!((statement.post, statement.halt, statement.weights), (zero, None, [0, 0]));
    assert_eq!(
        (statement.input, statement.pre),
        (InputCommitment::of(&commanded.command, None), moved.claim()),
        "over the claim's own state"
    );
    let mut later = Witness::decode(&guest.witness).expect("decodes");
    let latest = format!(r#""protocol_version":"{}""#, format!("{:?}", ProtocolVersion::LATEST).to_lowercase());
    let encoding = String::from_utf8(later.engine.clone()).expect("JSON");
    assert!(encoding.contains(&latest), "the state names its version");
    later.engine = encoding.replace(&latest, &format!(r#""protocol_version":"{ahead}""#)).into_bytes();
    let stated = GuestInput { witness: later.encode(), ..guest.clone() };
    assert_eq!(run(&stated.encode()), named(&ahead));
    // A command that is no canonical encoding is stated malformed only over a state this build reads.
    let garbage = b"not a command".to_vec();
    let unread = GuestInput { command: garbage.clone(), witness: reseated(&later, &garbage).encode(), ..guest.clone() };
    assert_eq!(run(&unread.encode()), named(&ahead), "a malformed command over a state ahead");
    // Nor over a state that is not the claim's: a readable one under another root.
    let mut elsewhere = reseated(&witness, &garbage);
    elsewhere.claim.root = B256::repeat_byte(9);
    let unproven = GuestInput { command: garbage, witness: elsewhere.encode(), ..guest };
    assert!(matches!(run(&unproven.encode()), Err(GuestError::Witness(_))), "a malformed command over another state");
}

#[test]
fn a_statement_encodes_as_its_abi_tuple_and_decodes_back() {
    let statement = Statement {
        binding: Binding {
            chain_id: 42_161,
            vault: Address::repeat_byte(0x11),
            game: Address::repeat_byte(0x22),
            release: B256::repeat_byte(0x33),
            step: 7,
        },
        input: InputCommitment { root: B256::repeat_byte(0x44), len: 1_000, seal: Some(B256::repeat_byte(0x55)) },
        pre: Claim { root: B256::repeat_byte(0x66), continuation: B256::repeat_byte(0x77) },
        post: Claim { root: B256::repeat_byte(0x88), continuation: B256::repeat_byte(0x99) },
        halt: Some(B256::repeat_byte(0xcc)),
        lists: [B256::repeat_byte(0xaa), B256::repeat_byte(0xbb)],
        weights: [3, 0],
        malformed: false,
    };
    let bytes = statement.encode();
    assert_eq!(bytes.len(), 18 * 32);
    let word = |at: usize| &bytes[at * 32..(at + 1) * 32];
    assert_eq!(word(0)[24..], 42_161u64.to_be_bytes());
    assert_eq!(word(1)[12..], [0x11; 20]);
    assert_eq!(word(4)[24..], 7u64.to_be_bytes());
    assert_eq!(word(7), [0x55; 32]);
    assert_eq!(word(15)[24..], 0u64.to_be_bytes());
    assert_eq!(word(16), [0xcc; 32]);
    assert_eq!(word(17), [0; 32]);
    assert_eq!(Statement::decode(&bytes), Ok(statement));
    let malformed = Statement { halt: None, malformed: true, ..statement };
    assert_eq!(malformed.encode()[17 * 32 + 31], 1);
    assert_eq!(Statement::decode(&malformed.encode()), Ok(malformed));
    let unsealed = Statement { input: InputCommitment { seal: None, ..statement.input }, ..statement };
    assert_eq!(Statement::decode(&unsealed.encode()), Ok(unsealed));
    assert!(matches!(Statement::decode(&bytes[..100]), Err(GuestError::Malformed(_))));
}

// ── Helpers ──

/// The witness, input and outcome of the first unit of a BTC order's dispatch at the latest version.
fn order_unit() -> (Witness, CommandInput, Outcome) {
    unit_of(|unit| unit.outcome.report.phase == Phase::Dispatch)
}

/// `witness` with its claim's continuation holding the I of the command bytes `command`, as a defender that posted
/// them would have made it.
fn reseated(witness: &Witness, command: &[u8]) -> Witness {
    let mut reseated = witness.clone();
    reseated.continuation.input = InputCommitment::of(command, None);
    reseated.claim.continuation = reseated.continuation.hash();
    reseated
}

/// A log at the latest version, with a funded bystander and a pending deposit, that ends with a BTC order.
fn order_log() -> Vec<Sequenced> {
    let mut h = Harness::emitting_at(ProtocolVersion::LATEST, 1_000_000);
    let client = Client::new(11);
    attest(&mut h, &client);
    fund(&mut h, &client, "50000");
    // An account the order reads nothing of, and a deposit pending its account's eligibility.
    let bystander = Client::new(12);
    attest(&mut h, &bystander);
    fund(&mut h, &bystander, "1000");
    let unattested = Client::new(13).account;
    let deposit = AccessDeposit {
        account: Some(unattested),
        payer: Some(unattested),
        amount: crate::common::f("1000"),
        chain_ref: "0xpending".into(),
    };
    let hash = crate::eip712::deposit_screening_hash(&deposit);
    let screened = evidence(&h, hash, Some(unattested), Some(unattested));
    let events = h.cmd(Command::AccessDeposit { deposit, evidence: screened });
    assert!(matches!(events.as_slice(), [Event::DepositPending { .. }]), "{events:?}");
    h.price(BTC, "100000");
    trade(&mut h, &client, BTC, Side::Buy, "0.1", "100000");
    h.log
}

/// The witness, input and outcome of the first unit of a BTC order at the latest version that `wanted` picks.
fn unit_of(wanted: impl Fn(&Unit<'_>) -> bool) -> (Witness, CommandInput, Outcome) {
    let log = order_log();
    let mut found = None;
    prove_log(&log, |unit| {
        let order = matches!(unit.input.sequenced().cmd, Command::AccessOrder { .. });
        if found.is_none() && order && wanted(unit) {
            found = Some((unit.witness.clone(), unit.input.clone(), unit.outcome.clone()));
        }
    });
    found.expect("the order's unit proves from its witness")
}

fn binding(step: u64) -> Binding {
    Binding {
        chain_id: 421_614,
        vault: Address::repeat_byte(1),
        game: Address::repeat_byte(2),
        release: B256::repeat_byte(3),
        step,
    }
}

fn version_number(version: ProtocolVersion) -> u64 {
    format!("{version:?}")[1..].parse().expect("V and a number")
}
