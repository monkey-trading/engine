//! The zkVM guest's step (`engine_core::guest`) at every boundary of every reference log from `V116` on: each unit's
//! input, as the guest reads it, runs from the witness of an honest side's list to a statement whose claim before the
//! step is the witness's and whose claim after it is the one uninterrupted execution reaches (`common::witness`), so a
//! guest resuming sparsely from any boundary proves what the whole replay does.

mod common;

use std::path::Path;

use alloy_primitives::{Address, keccak256};
use common::reference::ReferenceEntry;
use common::witness::prove_log;
use engine_core::command::Sequenced;
use engine_core::eip712::B256;
use engine_core::guest::{Binding, GuestInput, Statement, run};
use engine_core::protocol::ProtocolVersion;

#[test]
fn every_unit_of_every_reference_log_from_v116_proves_through_the_guest_to_the_whole_replays_claim() {
    let logs = reference_logs_from(ProtocolVersion::V116);
    assert!(logs.len() >= 5, "{} reference logs reach V116", logs.len());
    // Each log on a thread of its own; a failed log's panic fails the test when its thread is joined.
    std::thread::scope(|scope| {
        for (name, log) in &logs {
            scope.spawn(move || through_the_guest(name, log));
        }
    });
}

/// Replays `log` unit by unit, each unit from `V116` on through the guest's input, whose statement must start from the
/// witness's claim and reach the whole replay's.
fn through_the_guest(name: &str, log: &[Sequenced]) {
    let mut stepped = 0;
    let proved = prove_log(log, |unit| {
        let binding = Binding {
            chain_id: 42_161,
            vault: Address::repeat_byte(0x0a),
            game: Address::repeat_byte(0x0b),
            release: B256::repeat_byte(0x0c),
            step: unit.continuation.units(),
        };
        let input = GuestInput::new(binding, unit.witness, unit.input);
        let at = format!("{name}: seq {} unit {}", unit.input.sequenced().seq, binding.step);
        let statement = run(&input.encode()).unwrap_or_else(|e| panic!("{at}: {e}"));
        assert_eq!(statement.pre, unit.witness.claim(), "{at}");
        assert_eq!(statement.post, unit.outcome.claim, "{at}: the whole replay's claim after the unit");
        assert_eq!(statement.input, unit.input.commitment(), "{at}");
        assert_eq!(statement.binding, binding, "{at}");
        assert_eq!(statement.lists, input.lists.clone().map(keccak256), "{at}");
        assert_eq!(statement.weights, unit.outcome.weights, "{at}");
        assert_eq!((statement.halt, statement.malformed), (unit.outcome.continuation.halted(), false), "{at}");
        assert_eq!(Statement::decode(&statement.encode()), Ok(statement), "{at}");
        stepped += 1;
    });
    assert!(stepped > 0 && stepped == proved.sparse, "{name}: {stepped} units through the guest, {proved:?}");
}

/// Every reference log of a version from `from` on, which its name, `v<N>` and any suffix, gives, by name.
fn reference_logs_from(from: ProtocolVersion) -> Vec<(String, Vec<Sequenced>)> {
    let floor: u64 = format!("{from:?}")[1..].parse().expect("V and a number");
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/reference");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .expect("the reference logs")
        .map(|entry| entry.expect("an entry").file_name().to_string_lossy().into_owned())
        .filter(|name| {
            let number = name.strip_prefix('v').and_then(|rest| rest.split(['.', '-']).next());
            name.ends_with(".jsonl") && number.and_then(|number| number.parse::<u64>().ok()).is_some_and(|n| n >= floor)
        })
        .collect();
    names.sort();
    names
        .into_iter()
        .map(|name| {
            let text = std::fs::read_to_string(dir.join(&name)).expect("a reference log");
            let log = text
                .lines()
                .map(|line| serde_json::from_str::<ReferenceEntry>(line).expect("an entry").sequenced)
                .collect();
            (name, log)
        })
        .collect()
}
