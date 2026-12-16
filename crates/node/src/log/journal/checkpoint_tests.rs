//! The `mac` a sequencer puts right before every checkpoint entry: a read that goes on from a checkpoint, as a start
//! from a snapshot of it does, knows from it the lines the first MAC after the checkpoint binds, with no segment before
//! the checkpoint's on the host, and a line the host puts after the checkpoint is among them (#1661).

use engine_core::command::Command;
use engine_core::eip712::B256;
use engine_core::types::AccountId;

use crate::log::{LogEntry, Offset, SegmentedLog, SignerKey, list_segments};
use crate::tee::EnclaveKey;
use crate::test_support::{
    CHECKPOINT_EVERY, SEGMENT_COMMANDS, TestSequencer, plant_signer_entry_before_entry, scratch_dir,
};

#[tokio::test(flavor = "multi_thread")]
async fn a_read_from_a_checkpoint_knows_the_lines_its_next_mac_binds_without_the_segments_before_it() {
    // A checkpoint over the first command of a segment after the first: in its segment, only the MAC right before it
    // says where the lines the next MAC binds begin.
    let seq = (1..)
        .map(|n| n * CHECKPOINT_EVERY - 1)
        .find(|seq| seq % SEGMENT_COMMANDS == 0)
        .expect("a checkpoint opens a segment");
    let dir = scratch_dir("journal-checkpoint-mac");
    let node = TestSequencer::start(&dir, 1024);
    while node.next_seq().await <= seq + 1 {
        node.submit(Command::Tick).await;
    }
    node.stop().await;
    let whole = after_checkpoint(&dir, seq);
    assert!(whole.lines.is_some(), "a read of the whole log knows the lines the MAC after the checkpoint binds");

    // The host holds no segment before the checkpoint's, as after the local window removed them.
    for (first, path) in list_segments(&dir).unwrap() {
        if first < seq {
            std::fs::remove_file(path).unwrap();
        }
    }
    assert_eq!(after_checkpoint(&dir, seq), whole, "a read from the checkpoint finds the same lines");

    // A key the host puts after the checkpoint, before the MAC: the read finds it among the lines that MAC binds.
    let planted = SignerKey::of(AccountId([0x77; 20]), EnclaveKey::generate().pq_public_key());
    assert!(plant_signer_entry_before_entry(&dir, &planted, &whole.next), "the line is put after the checkpoint");
    let read = after_checkpoint(&dir, seq);
    assert!(read.lines.is_some() && read.lines != whole.lines, "the planted line is among the lines: {read:?}");
}

// ── Helpers ──

/// What a read from the checkpoint at `seq` finds after it: the entry right after it, and the lines the first MAC after
/// it binds, if the read knows them.
#[derive(Debug, PartialEq)]
struct After {
    next: LogEntry,
    lines: Option<B256>,
}

/// What a read of the log in `dir` from the command at `seq`, as a start from a snapshot of its checkpoint reads it,
/// finds after that checkpoint.
fn after_checkpoint(dir: &std::path::Path, seq: u64) -> After {
    let (mut checkpoint, mut next, mut lines) = (false, None, None);
    SegmentedLog::open_from(dir, Offset::start_of(seq), |entry| {
        match &entry {
            LogEntry::Checkpoint(held) if held.seq == seq => checkpoint = true,
            LogEntry::Mac(mac) if checkpoint && lines.is_none() => lines = Some(mac.lines),
            _ => {}
        }
        if checkpoint && next.is_none() && !matches!(&entry, LogEntry::Checkpoint(held) if held.seq == seq) {
            next = Some(entry);
        }
        Ok(())
    })
    .unwrap();
    let lines = lines.expect("a MAC after the checkpoint");
    After { next: next.expect("an entry after the checkpoint"), lines }
}
