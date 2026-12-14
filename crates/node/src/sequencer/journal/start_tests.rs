//! A start's first entry. A handover's predecessor follows its successor from its own log, whose last segment the
//! handover listed, and a listed segment takes no entry but a command after it: the successor's start must add
//! nothing to the log before its first command.

use super::*;

use engine_core::command::Command;

use crate::log::{CheckpointParent, Offset, SegmentedLog, offset_of};
use crate::sequencer::Request;
use crate::standby::Follower;
use crate::test_support::{SEGMENT_COMMANDS, TestSequencer, log_entries, scratch_dir, sequencer_config, trusted_now};

const DOMAIN: CheckpointDomain = CheckpointDomain { chain_id: 31_337, vault: AccountId([0; 20]) };

#[tokio::test(flavor = "multi_thread")]
async fn a_predecessors_listed_copy_takes_what_its_successor_appends() {
    handed_over("sealed", TestSequencer::start).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_predecessor_from_before_the_seals_takes_what_its_successor_appends() {
    // The successor's key has sealed none of the commands it takes, which the final checkpoint ends: its first seal,
    // over its own first command, covers them through the cumulative prefix.
    handed_over("before-seals", TestSequencer::start_before_journal).await;
}

// ── Helpers ──

/// A predecessor `start` starts hands over at its final checkpoint; the successor takes its log into a copy, starts
/// on it, ends a batch and seals the log's end, then sequences a command and seals it; and the predecessor's own log
/// takes the successor's entries past its tip as a following member's copy does, ending up entry for entry the same.
async fn handed_over(name: &str, start: fn(&std::path::Path, usize) -> TestSequencer) {
    let predecessor = scratch_dir(&format!("start-entry-predecessor-{name}"));
    let successor = scratch_dir(&format!("start-entry-successor-{name}"));
    let node = start(&predecessor, 1024);
    for _ in 0..3 {
        node.submit(Command::Tick).await;
    }
    let (reply, stopped) = tokio::sync::oneshot::channel();
    node.tx.send(Request::FinalCheckpoint(reply)).await.unwrap();
    stopped.await.unwrap().unwrap();
    node.stop().await;
    let handed = log_entries(&predecessor);
    let listed = SegmentedLog::open(&predecessor, |_| Ok(())).unwrap();
    assert!(!listed.has_open_tail(), "the handover lists the predecessor's last segment");
    drop(listed);

    // The successor's copy takes the log as a follower does, its last segment open, and its sequencer starts on it.
    let mut copy = follower(&successor);
    copy.take_entries(None, &lines(&handed)).unwrap();
    let Some(LogEntry::Checkpoint(head)) = handed.iter().rev().find(|entry| !matches!(entry, LogEntry::Mac(_))) else {
        panic!("the predecessor's log ends at its final checkpoint")
    };
    let parent = CheckpointParent { has_checkpoint: true, seq: head.seq, root: head.root.parse().unwrap() };
    let log = copy.into_log(Some(parent), signer(), None).unwrap();
    let (stream, _) = tokio::sync::broadcast::channel(16);
    let (withdrawals, _) = tokio::sync::mpsc::unbounded_channel();
    let (manifest, _) = tokio::sync::watch::channel(Default::default());
    let key = Arc::new(EnclaveKey::test_key());
    let mut seq =
        Sequencer::recover_from(log, sequencer_config(&successor, manifest), key, stream, withdrawals).unwrap();
    // Before its first command the start meets what its loop and a drain do: a batch's end, where a clean seal may be
    // held into place, and the log end's seal, which waits for any seal asked for.
    seq.flush_holding().unwrap();
    seq.seal_log_end().unwrap();
    seq.flush().unwrap();
    seq.trust(trusted_now()).unwrap();
    seq.sequence(Command::Tick).unwrap().expect("trusted time admits the stamp");
    seq.seal_log_end().unwrap();
    seq.flush().unwrap();
    drop(seq);

    // The predecessor follows the successor from its own log.
    let written = log_entries(&successor);
    let mut predecessor_copy = follower(&predecessor);
    let past = past_command(&written, head.seq);
    predecessor_copy.take_entries(Some(Offset::start_of(head.seq)), &past).unwrap();
    drop(predecessor_copy);
    assert_eq!(log_entries(&predecessor), written, "the predecessor's copy holds the successor's log");
    let first = written.get(handed.len()).expect("the successor appended");
    assert!(matches!(first, LogEntry::Command(_)), "the start's first entry is a command: {first:?}");
    crate::test_support::assert_checkpoints_follow_their_signers_commands(&written);
    let first_seal = written[handed.len()..].iter().find_map(|entry| match entry {
        LogEntry::Pq(seal) => Some(seal.seq),
        _ => None,
    });
    assert_eq!(first_seal, Some(head.seq + 1), "the start's first seal names its own first command");
}

/// A follower's copy in `dir`, following the test key's enclave.
fn follower(dir: &std::path::Path) -> Follower {
    Follower::open(dir, SEGMENT_COMMANDS, DOMAIN, signer(), [signer()].into(), None, |_| {}).unwrap()
}

/// The test key's address.
fn signer() -> AccountId {
    AccountId(EnclaveKey::test_key().address())
}

/// `entries` as the JSON lines a log holds them in.
fn lines<'a>(entries: impl IntoIterator<Item = &'a LogEntry>) -> Vec<u8> {
    entries.into_iter().flat_map(|entry| [serde_json::to_vec(entry).unwrap(), b"\n".to_vec()].concat()).collect()
}

/// The lines of `entries` after the command at `seq`, as a tail past a copy whose tip is that command.
fn past_command(entries: &[LogEntry], seq: u64) -> Vec<u8> {
    let mut previous = None;
    let past = entries.iter().filter(|entry| {
        let offset = offset_of(previous, entry).unwrap();
        previous = Some(offset);
        offset > Offset::start_of(seq)
    });
    lines(past.collect::<Vec<_>>())
}
