//! The log's journal entries as tests that predate them read a log: what a log ends at past them, and a log without
//! them; and a tail a quantum forger of ECDSA would append to a log.

use std::io::Write as _;

use engine_core::command::{Command, Sequenced};
use engine_core::eip712::B256;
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

/// The number of commands the log in `dir` holds.
pub fn logged_commands(dir: &std::path::Path) -> usize {
    let entries = crate::test_support::log_entries(dir);
    entries.iter().filter(|entry| matches!(entry, LogEntry::Command(_))).count()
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

/// Requires every checkpoint in `entries` to be signed by the key that sealed the last command before it: each start
/// writes a command before any checkpoint, so a signer's first entry after another's is a command, which alone ends
/// a run of an enclave's writes (`frontier::Run`).
pub fn assert_checkpoints_follow_their_signers_commands(entries: &[LogEntry]) {
    let mut sealer = None;
    for entry in entries {
        match entry {
            LogEntry::Command(command) => sealer = command.seal.as_ref().map(|seal| seal.signer),
            LogEntry::Checkpoint(checkpoint) => assert_eq!(
                checkpoint.signer.parse::<AccountId>().ok(),
                sealer,
                "the checkpoint at seq {} follows a command another key sealed",
                checkpoint.seq
            ),
            LogEntry::Mac(_) | LogEntry::Withdrawal(_) | LogEntry::Pq(_) | LogEntry::Signer(_) | LogEntry::Link(_) => {}
        }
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

/// Makes every journal MAC of the log in `dir` again under the test key's journal key, over its offset, the seal link
/// before it and the lines since the MAC before it as they now stand (`log::journal::lines`), relisting each segment
/// that changes, and ends the log with one more, as the enclave ends a batch: a log a test rewrote then holds MACs the
/// enclave's own recovery verifies, as only a holder of the journal key could make, and ends where that recovery keeps
/// every entry, for what the test checks after it. It reads the segments the host holds, and when a start from a
/// snapshot removed the log's first ones, makes MACs only from a checkpoint in them on, where the seal link is known,
/// and a MAC whose lines it cannot know over none.
pub fn end_with_mac(dir: &std::path::Path) {
    use crate::log::journal::lines::Lines;
    let key = EnclaveKey::test_key().journal_mac_key();
    let domain = CheckpointDomain { chain_id: 31_337, vault: AccountId([0; 20]) };
    let (mut link, mut at) = (B256::ZERO, None);
    let files = crate::log::list_segments(dir).unwrap();
    let log_starts = files.first().is_some_and(|(seq, _)| *seq == 0);
    let (mut lines, mut linked) = if log_starts { (Lines::from_start(), true) } else { (Lines::default(), false) };
    for (_, path) in &files {
        let bytes = std::fs::read(path).unwrap();
        let mut made = Vec::with_capacity(bytes.len());
        for line in bytes.split_inclusive(|byte| *byte == b'\n') {
            let entry = serde_json::from_slice::<LogEntry>(line).ok().filter(|_| line.ends_with(b"\n"));
            let Some(entry) = entry else {
                lines.take(line, false);
                made.extend_from_slice(line);
                continue;
            };
            let offset = crate::log::offset_of(at, &entry).unwrap();
            at = Some(offset);
            let line = match &entry {
                LogEntry::Mac(_) if linked => {
                    let mac = key.entry(domain, offset, link, lines.digest().unwrap_or(B256::ZERO));
                    [serde_json::to_vec(&LogEntry::Mac(mac)).unwrap(), b"\n".to_vec()].concat()
                }
                _ => line.to_vec(),
            };
            match &entry {
                LogEntry::Command(command) => link = command_link(link, command).unwrap(),
                LogEntry::Checkpoint(checkpoint) => (link, linked) = (checkpoint_link(checkpoint).unwrap(), true),
                _ => {}
            }
            lines.take(&line, matches!(entry, LogEntry::Mac(_)));
            made.extend(line);
        }
        if made != bytes {
            super::rewrite::relist(dir, &path.file_name().unwrap().to_string_lossy(), &made);
        }
    }
    let at = at.expect("an entry").next();
    let mac = key.entry(domain, at, link, lines.digest().unwrap_or(B256::ZERO));
    let newest = files.last().expect("a segment").1.clone();
    let mut file = std::fs::OpenOptions::new().append(true).open(newest).unwrap();
    writeln!(file, "{}", serde_json::to_string(&LogEntry::Mac(mac)).unwrap()).unwrap();
}
