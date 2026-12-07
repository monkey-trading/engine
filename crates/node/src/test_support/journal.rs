//! The log's journal entries as tests that predate them read a log: what a log ends at past them, and a log without
//! them; and a tail a quantum forger of ECDSA would append to a log.

use std::io::Write as _;

use engine_core::command::{Command, Sequenced};
use engine_core::types::AccountId;

use crate::log::command_seal::{checkpoint_link, command_link};
use crate::log::{Checkpoint, CheckpointDomain, CommandEntry, LogEntry};
use crate::tee::EnclaveKey;

/// Writes `count` ticks into the log in `dir` on the test sequencer, sealing every batch, as seconds of flow do: a log
/// whose checkpoints a seal mostly follows in their own segment.
pub async fn sealed_ticks(dir: &std::path::Path, count: usize) {
    let node = crate::test_support::TestSequencer::start_sealing_every_batch(dir, 1024);
    for _ in 0..count {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
}

/// Whether `entry` is a journal entry: a `pq` seal, a `mac` or a `signer` key.
pub fn is_journal(entry: &LogEntry) -> bool {
    matches!(entry, LogEntry::Pq(_) | LogEntry::Mac(_) | LogEntry::Signer(_))
}

/// `entries` without their journal entries, as a release from before them writes a log.
pub fn without_journal(entries: Vec<LogEntry>) -> Vec<LogEntry> {
    entries.into_iter().filter(|entry| !is_journal(entry)).collect()
}

/// The last of `entries` other than a journal entry: what a batch wrote before the `mac` that ends it.
pub fn last_written(entries: &[LogEntry]) -> Option<&LogEntry> {
    entries.iter().rev().find(|entry| !is_journal(entry))
}

/// The checkpoint `entries` end at, past the journal entries after it.
pub fn final_checkpoint(entries: &[LogEntry]) -> Option<&Checkpoint> {
    match last_written(entries)? {
        LogEntry::Checkpoint(checkpoint) => Some(checkpoint),
        _ => None,
    }
}

/// Appends to the log in `dir` the next command, sealed by the test key over the link the log's chain gives it in the
/// test sequencer's deployment, as a quantum forger of ECDSA would write it, with no journal MAC; returns its seq.
pub fn forge_command(dir: &std::path::Path) -> u64 {
    let entries = crate::test_support::log_entries(dir);
    let replayed = crate::sequencer::replay(&entries).expect("the log replays");
    let last = entries.iter().rev().find_map(|entry| match entry {
        LogEntry::Command(command) => Some(command.sequenced.clone()),
        _ => None,
    });
    let last = last.expect("a command");
    let mut forged = CommandEntry {
        sequenced: Sequenced { seq: last.seq + 1, ts: last.ts + 1, cmd: Command::Tick },
        events: Some(Vec::new()),
        seal: None,
    };
    let domain = CheckpointDomain { chain_id: 31_337, vault: AccountId([0; 20]) };
    forged.seal =
        Some(EnclaveKey::test_key().seal_command(domain, command_link(replayed.origin.link, &forged).unwrap()));
    let newest = crate::log::list_segments(dir).unwrap().pop().expect("a segment").1;
    let mut file = std::fs::OpenOptions::new().append(true).open(newest).unwrap();
    writeln!(file, "{}", serde_json::to_string(&LogEntry::Command(forged)).unwrap()).unwrap();
    last.seq + 1
}

/// Ends the log in `dir` with a journal MAC under the test key's journal key, at the offset it takes over the seal
/// link the log's chain gives there, as the enclave ends a batch: a log a test rewrote then ends where the enclave's
/// own recovery keeps every entry, for what the test checks after it. It reads the segments the host holds, from a
/// checkpoint in them on when a start from a snapshot removed the log's first ones.
pub fn end_with_mac(dir: &std::path::Path) {
    let (mut link, mut at) = (engine_core::eip712::B256::ZERO, None);
    let held = crate::log::list_segments(dir).unwrap().into_iter().flat_map(|(_, path)| {
        let bytes = std::fs::read(path).unwrap();
        let lines: Vec<Vec<u8>> = bytes.split_inclusive(|byte| *byte == b'\n').map(<[u8]>::to_vec).collect();
        lines.into_iter().filter_map(|line| serde_json::from_slice::<LogEntry>(&line).ok())
    });
    for entry in held {
        at = Some(crate::log::offset_of(at, &entry).unwrap());
        match &entry {
            LogEntry::Command(command) => link = command_link(link, command).unwrap(),
            LogEntry::Checkpoint(checkpoint) => link = checkpoint_link(checkpoint).unwrap(),
            _ => {}
        }
    }
    let at = at.expect("an entry").next();
    let domain = CheckpointDomain { chain_id: 31_337, vault: AccountId([0; 20]) };
    let mac = EnclaveKey::test_key().journal_mac_key().entry(domain, at, link);
    let newest = crate::log::list_segments(dir).unwrap().pop().expect("a segment").1;
    let mut file = std::fs::OpenOptions::new().append(true).open(newest).unwrap();
    writeln!(file, "{}", serde_json::to_string(&LogEntry::Mac(mac)).unwrap()).unwrap();
}
