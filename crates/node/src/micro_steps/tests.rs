use std::path::PathBuf;

use engine_core::types::AccountId;

use super::*;
use crate::log::{CheckpointDomain, CommandSeal};

/// Every node reference log replays unit by unit: each command's units release its logged events and halt at its
/// entry's identity in the command prefix, whole for the unsealed entries the logs hold and in 64 KiB chunks for
/// the same entries under a v2 seal on every odd seq, and the state at each checkpoint has its root.
#[test]
fn every_node_reference_log_replays_unit_by_unit_to_its_events_and_digests() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/reference");
    let mut logs: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("the reference directory")
        .map(|entry| entry.expect("an entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .collect();
    logs.sort();
    assert!(!logs.is_empty());
    for path in logs {
        let mut engine = Engine::new();
        let mut chunked = 0;
        log::read_file(&path, |entry| {
            match entry {
                LogEntry::Command(mut command) => {
                    if command.sequenced.seq % 2 == 1 {
                        command.seal = Some(v2_seal());
                        chunked += 1;
                    }
                    step_command(&mut engine, &command)?;
                }
                LogEntry::Checkpoint(checkpoint) => {
                    assert_eq!(format!("0x{}", hex::encode(engine.state_root())), checkpoint.root);
                }
                _ => {}
            }
            Ok(())
        })
        .unwrap_or_else(|error| panic!("{}: {error:#}", path.display()));
        assert!(chunked > 0, "{}: no entry hashed in chunks", path.display());
    }
}

#[test]
fn a_command_whose_logged_events_differ_is_refused() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/reference/v3.jsonl");
    let mut engine = Engine::new();
    let mut first = None;
    log::read_file(&path, |entry| {
        if let (LogEntry::Command(command), None) = (entry, &first) {
            first = Some(command);
        }
        Ok(())
    })
    .unwrap();
    let mut command = first.expect("a command");
    command.events.as_mut().expect("logged events").push(Event::AdminApplied);
    let error = step_command(&mut engine, &command).unwrap_err();
    assert!(format!("{error:#}").contains("other events than the log holds"), "{error:#}");
}

// ── Helpers ──

/// A v2 seal, whose signature is never checked here.
fn v2_seal() -> CommandSeal {
    CommandSeal {
        domain: CheckpointDomain { chain_id: 31_337, vault: AccountId([0xaa; 20]) },
        signer: AccountId([0x11; 20]),
        signature: format!("0x{}", "ab".repeat(65)),
        epoch: Some(1),
    }
}
