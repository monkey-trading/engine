//! The signed heads the watcher keeps.

use alloy::primitives::{Address, B256};
use base64::Engine as _;

use crate::log_heads::{Head, HeadV2, Hold, SignedHead};
use crate::test_support::scratch_dir;
use crate::watch::evidence::Heads;

/// A head of `epoch` at `seq`, signed at 1,000, whose link is `link`.
fn head(epoch: u64, seq: u64, link: u8) -> SignedHead {
    let head = HeadV2 {
        head: Head { seq, link: B256::repeat_byte(link) },
        parent: None,
        turn: 0,
        position: 0,
        release: B256::ZERO,
        generation: 0,
        stamp: 0,
        signed_at: 1_000,
        hold: Hold::Live,
        confirmer: Address::ZERO,
        block_number: 0,
        block_hash: B256::ZERO,
    };
    // An ML-DSA half of its own per head, as base64: a fault proof needs both halves of each head.
    let pq_signature = base64::engine::general_purpose::STANDARD.encode([seq as u8, link].repeat(8));
    SignedHead { epoch, head, signature: format!("0x{}", "11".repeat(65)), pq_signature }
}

fn lines(dir: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("heads.jsonl")).unwrap().lines().map(str::to_owned).collect()
}

#[test]
fn two_heads_that_differ_only_in_their_link_are_both_kept_and_a_whole_repeat_is_not() {
    let dir = scratch_dir("watch-evidence-conflict");
    let mut heads = Heads::open(&dir).unwrap();
    // The same epoch, seq and signing time: the pair a signer that equivocates sends.
    heads.keep(head(1, 7, 1));
    heads.keep(head(1, 7, 2));
    heads.keep(head(1, 7, 1));
    assert_eq!(lines(&dir).len(), 2, "both conflicting heads, and the repeat once");
    // A restart remembers what the file holds.
    let mut reopened = Heads::open(&dir).unwrap();
    reopened.keep(head(1, 7, 2));
    reopened.keep(head(1, 8, 3));
    assert_eq!(lines(&dir).len(), 3, "a head the file holds is not written again after a restart");
    assert_eq!(reopened.waiting(), 0);
    // Each line holds the head whole, both halves.
    let read: Vec<SignedHead> = lines(&dir).iter().map(|line| serde_json::from_str(line).unwrap()).collect();
    let halves: Vec<_> = read.iter().map(|kept| kept.pq_signature.clone()).collect();
    let sent: Vec<_> = [head(1, 7, 1), head(1, 7, 2), head(1, 8, 3)].map(|sent| sent.pq_signature).to_vec();
    assert_eq!(halves, sent, "each line keeps its head's ML-DSA half");
}

#[test]
fn a_last_line_a_crash_left_unterminated_is_kept_apart_from_the_next_head() {
    let dir = scratch_dir("watch-evidence-torn");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("heads.jsonl"), "{\"epoch\":1,\"head\":{").unwrap();
    let mut heads = Heads::open(&dir).unwrap();
    heads.keep(head(1, 9, 4));
    let held = lines(&dir);
    assert_eq!(held.len(), 2, "the torn line and the head are separate lines: {held:?}");
    assert!(serde_json::from_str::<SignedHead>(&held[1]).is_ok(), "the head is whole");
}

#[test]
fn a_head_written_after_a_rollback_that_failed_starts_a_line_of_its_own() {
    let dir = scratch_dir("watch-evidence-rollback");
    let path = dir.join("heads.jsonl");
    let mut heads = Heads::open(&dir).unwrap();
    heads.keep(head(1, 9, 4));
    // A write fails part way, and the file cannot be cut back to where it began.
    heads.fail_writes(&path, "{\"epoch\":1,\"head\":{\"seq\":10");
    heads.keep(head(1, 10, 5));
    assert_eq!(heads.waiting(), 1, "the head stays queued while writes fail");
    heads.restore_writes(&path);
    heads.retry();
    heads.keep(head(1, 11, 6));
    let held = lines(&dir);
    assert_eq!(held.len(), 4, "the first head, the prefix, and the two heads after it: {held:?}");
    assert!(serde_json::from_str::<SignedHead>(&held[1]).is_err(), "the prefix stays a line of its own");
    for line in [&held[0], &held[2], &held[3]] {
        assert!(serde_json::from_str::<SignedHead>(line).is_ok(), "each head is whole: {line}");
    }
}

#[test]
fn the_heads_kept_are_held_by_epoch_and_seq_across_a_restart_and_each_is_fresh_once() {
    let dir = scratch_dir("watch-evidence-held");
    let mut heads = Heads::open(&dir).unwrap();
    let (one, other) = (head(2, 7, 1), head(2, 7, 9));
    heads.keep(one.clone());
    heads.keep(other.clone());
    heads.keep(one.clone());
    heads.keep(head(3, 7, 1));
    assert_eq!(heads.at(2, 7), [one.clone(), other.clone()], "both heads at one seq are held, a repeat once");
    assert!(heads.at(2, 8).is_empty() && heads.at(1, 7).is_empty());
    assert_eq!(heads.take_fresh().into_iter().collect::<Vec<_>>(), [(2, 7), (3, 7)]);
    assert!(heads.take_fresh().is_empty(), "each is fresh once");
    drop(heads);
    let mut reopened = Heads::open(&dir).unwrap();
    assert_eq!(reopened.at(2, 7), [one, other], "a restart holds what the file keeps");
    assert_eq!(reopened.take_fresh().into_iter().collect::<Vec<_>>(), [(2, 7), (3, 7)], "what a start reads is fresh");
    assert!(reopened.take_fresh().is_empty());
}

#[test]
fn a_start_reads_the_file_a_line_at_a_time_and_holds_only_its_last_heads() {
    let dir = scratch_dir("watch-evidence-long");
    std::fs::create_dir_all(&dir).unwrap();
    // A line longer than any head and one that is not UTF-8, as a damaged disk can leave, then more heads than are held.
    let mut text = vec![b'x'; crate::watch::lines::MAX_LINE * 2];
    text.extend(b"\n\xff\xfe\n");
    let count = 4_096 + 10;
    for seq in 0..count {
        text.extend(serde_json::to_vec(&head(1, seq, 1)).unwrap());
        text.push(b'\n');
    }
    std::fs::write(dir.join("heads.jsonl"), text).unwrap();
    let mut heads = Heads::open(&dir).unwrap();
    assert!(heads.at(1, 9).is_empty(), "the oldest heads past the bound are not held");
    assert_eq!(heads.at(1, 10), [head(1, 10, 1)]);
    assert_eq!(heads.at(1, count - 1), [head(1, count - 1, 1)]);
    heads.keep(head(1, count - 1, 1));
    let written = std::fs::read(dir.join("heads.jsonl")).unwrap();
    let lines = written.iter().filter(|byte| **byte == b'\n').count() as u64;
    assert_eq!(lines, count + 2, "a head the file's last lines hold is not written again");
}

#[test]
fn a_clients_items_take_a_share_of_the_places_held_and_never_the_streams() {
    use crate::watch::evidence::Frames;
    use crate::watch::prove::artefact::{Kind, Signed, Source};

    let item = |seq: u64, source: Source| {
        let head = engine_wire::Head { epoch: 1, turn: 1, position: 1, seq, prefix: [seq as u8; 32] };
        let halves = (alloy::primitives::Bytes::from(vec![1; 65]), alloy::primitives::Bytes::new());
        Signed::v2(Kind::Frame, (&head, B256::repeat_byte(7)), halves, source)
    };
    let mut frames = Frames::shared();
    // The stream's frames fill the places, and a client then sends many more.
    for seq in 0..3_000 {
        frames.hold(item(seq, Source::Stream));
    }
    for seq in 10_000..14_000 {
        frames.hold(item(seq, Source::Client));
    }
    let streams = (0..3_000).filter(|seq| !frames.at(1, *seq).is_empty()).count();
    assert_eq!(streams, 3_000, "no stream frame was let go for a client's");
    let clients = (10_000..14_000).filter(|seq| !frames.at(1, *seq).is_empty()).count();
    assert_eq!(clients, 1_024, "a client's items hold a quarter of the places");
    assert!(frames.at(1, 10_000).is_empty() && !frames.at(1, 13_999).is_empty(), "the client's oldest go first");
}

#[test]
fn a_stream_frame_replaces_a_clients_copy_of_it_and_keeps_the_streams_place() {
    use crate::watch::evidence::Frames;
    use crate::watch::prove::artefact::{Kind, Signed, Source};

    let item = |seq: u64, source: Source| {
        let head = engine_wire::Head { epoch: 1, turn: 1, position: 1, seq, prefix: [seq as u8; 32] };
        let halves = (alloy::primitives::Bytes::from(vec![1; 65]), alloy::primitives::Bytes::new());
        Signed::v2(Kind::Frame, (&head, B256::repeat_byte(7)), halves, source)
    };
    let mut frames = Frames::shared();
    // A client sends the frame before the stream delivers it, and then fills its share.
    frames.hold(item(5, Source::Client));
    assert!(!frames.hold(item(5, Source::Stream)), "the frame is held already");
    assert_eq!(frames.at(1, 5)[0].source, Source::Stream, "as the stream's");
    for seq in 10_000..12_000 {
        frames.hold(item(seq, Source::Client));
    }
    assert!(!frames.at(1, 5).is_empty(), "the client's flood does not let the stream's frame go");
}
