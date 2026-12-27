//! The client's file of v2 answers and frames: whole lines only, read as bytes, each once, a line that does not parse or
//! is too long passed over, a few lines a poll, a line not done with read again, how far the file is read kept across
//! a restart, before the oldest line memory alone holds, and a file cut short read again; and the answers kept and the
//! stream's frames held.

use std::io::Write;

use alloy::primitives::{B256, Bytes};

use crate::watch::client::{Batch, ClientFile, MAX_LINES, MAX_READ, MAX_SCAN};
use crate::watch::evidence::{Answers, Frames};
use crate::watch::lines::MAX_LINE;
use crate::watch::prove::artefact::{Kind, Signed, Source};

/// A line naming a v2 `kind` of signer epoch 2 at `seq`, with the prefix 0x`byte`..`byte`.
fn line(kind: &str, seq: u64, byte: u8) -> String {
    let (prefix, sig) = (format!("0x{}", hex::encode([byte; 32])), format!("0x{}", "11".repeat(65)));
    let inner = format!("0x{}", "99".repeat(32));
    format!(
        r#"{{"kind":"{kind}","epoch":2,"turn":7,"position":1,"seq":{seq},"prefix":"{prefix}","inner":"{inner}","signature":"{sig}"}}"#
    )
}

fn seqs(batch: &Batch) -> Vec<u64> {
    batch.lines.iter().map(|(_, signed)| signed.seq).collect()
}

#[test]
fn a_clients_file_is_read_a_whole_line_at_a_time_each_once() {
    let dir = crate::test_support::scratch_dir("watch-client");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("answers.jsonl");
    let mut client = ClientFile::open(path.clone(), &dir);
    assert!(client.read_new().lines.is_empty(), "no file is no answer");
    let mut file = std::fs::File::create(&path).unwrap();
    let partial = line("frame", 11, 0xb2);
    write!(file, "{}\nnot json\n", line("answer", 10, 0xa1)).unwrap();
    // A line that is not UTF-8 is passed over like any other that does not parse.
    file.write_all(b"\xff\xfe{\n").unwrap();
    write!(file, "{}", &partial[..20]).unwrap();
    let batch = client.read_new();
    assert_eq!(seqs(&batch), [10], "the answer, not the lines that do not parse nor the partial one");
    let read = &batch.lines[0].1;
    assert_eq!((read.kind, read.source, read.prefix), (Kind::Answer, Source::Client, Some(B256::repeat_byte(0xa1))));
    assert!(read.pq_signature.is_empty(), "none given");
    client.done(&batch, None);
    writeln!(file, "{}", &partial[20..]).unwrap();
    let batch = client.read_new();
    assert_eq!(
        batch.lines.iter().map(|(_, signed)| (signed.kind, signed.seq)).collect::<Vec<_>>(),
        [(Kind::Frame, 11)]
    );
    assert_eq!(seqs(&client.read_new()), [11], "a line not done with is read again");
    client.done(&batch, None);
    assert!(client.read_new().lines.is_empty(), "each line once");
    // A file cut short is read again from its start.
    std::fs::write(&path, format!("{}\n", line("answer", 12, 0xc3))).unwrap();
    assert_eq!(seqs(&client.read_new()), [12]);
}

#[test]
fn a_line_longer_than_the_bound_is_passed_over_however_much_of_it_is_written() {
    let dir = crate::test_support::scratch_dir("watch-client-long");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("answers.jsonl");
    let mut file = std::fs::File::create(&path).unwrap();
    file.write_all(&vec![b'x'; MAX_LINE + 10]).unwrap();
    let mut client = ClientFile::open(path.clone(), &dir);
    let batch = client.read_new();
    assert!(batch.lines.is_empty());
    client.done(&batch, None);
    writeln!(file, "{}\n{}", "y".repeat(100), line("answer", 13, 0xd4)).unwrap();
    assert_eq!(seqs(&client.read_new()), [13], "the rest of the long line is passed over, and the line after it read");
}

#[test]
fn a_poll_reads_a_few_lines_and_a_restart_reads_on_from_where_the_last_run_stopped() {
    let dir = crate::test_support::scratch_dir("watch-client-progress");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("answers.jsonl");
    let all: Vec<String> = (0..MAX_LINES as u64 + 4).map(|seq| line("answer", seq, 0xa1)).collect();
    std::fs::write(&path, all.join("\n") + "\n").unwrap();
    let mut client = ClientFile::open(path.clone(), &dir);
    let batch = client.read_new();
    assert_eq!(seqs(&batch), (0..MAX_LINES as u64).collect::<Vec<_>>(), "at most its share of lines a poll");
    // A check that could not finish at the fifth line stops the read there.
    client.done(&batch, Some(batch.lines[4].0));
    drop(client);
    let mut reopened = ClientFile::open(path.clone(), &dir);
    let batch = reopened.read_new();
    assert_eq!(seqs(&batch), (4..4 + MAX_LINES as u64).collect::<Vec<_>>(), "a restart reads on from the stop");
    reopened.done(&batch, None);
    assert!(reopened.read_new().lines.is_empty(), "each line once");
    // Another file is read from its start.
    let other = dir.join("other.jsonl");
    std::fs::copy(&path, &other).unwrap();
    assert_eq!(seqs(&ClientFile::open(other, &dir).read_new())[0], 0);
}

#[test]
fn the_place_kept_stays_before_the_oldest_line_held_until_it_is_let_go_or_the_file_is_cut_short() {
    let dir = crate::test_support::scratch_dir("watch-client-held");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("answers.jsonl");
    std::fs::write(&path, (0..6).map(|seq| line("answer", seq, 0xa1)).collect::<Vec<_>>().join("\n") + "\n").unwrap();
    let mut client = ClientFile::open(path.clone(), &dir);
    let batch = client.read_new();
    // Memory alone holds the second and fourth lines; the read goes on past them.
    client.hold(batch.lines[1].0, batch.lines[1].1.clone(), false);
    client.hold(batch.lines[3].0, batch.lines[3].1.clone(), false);
    client.done(&batch, None);
    assert!(client.read_new().lines.is_empty(), "the read goes on past what memory holds");
    let reopened = || seqs(&ClientFile::open(path.clone(), &dir).read_new());
    assert_eq!(reopened(), [1, 2, 3, 4, 5], "a restart reads again from the oldest line held");
    // Once the oldest is let go, the place kept moves on to the next held, and past all once none is.
    client.release(|held| held.line.seq != 1);
    let none = client.read_new();
    client.done(&none, None);
    assert_eq!(reopened(), [3, 4, 5]);
    client.release(|_| false);
    let none = client.read_new();
    client.done(&none, None);
    assert!(reopened().is_empty());
    // A file cut short is read from its start, and a line held from it no longer holds its place, though its start
    // falls inside the new file.
    client.hold(batch.lines[1].0, batch.lines[1].1.clone(), false);
    std::fs::write(&path, [line("answer", 8, 0xa1), line("answer", 9, 0xa1)].join("\n") + "\n").unwrap();
    assert!(batch.lines[1].0 < std::fs::metadata(&path).unwrap().len());
    let cut = client.read_new();
    assert_eq!(seqs(&cut), [8, 9]);
    client.done(&cut, None);
    assert!(reopened().is_empty(), "the place kept is past the new file's lines");
    assert_eq!(client.orphans_mut().len(), 1, "the line held from the old file is kept to be written");
}

#[test]
fn a_line_naming_a_history_held_already_adds_nothing_unless_it_carries_a_half_the_held_one_lacks() {
    let dir = crate::test_support::scratch_dir("watch-client-held-repeats");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("answers.jsonl");
    let mut client = ClientFile::open(path, &dir);
    let line = |pq: &[u8]| {
        let head = engine_wire::Head { epoch: 2, turn: 7, position: 1, seq: 4, prefix: [0xa1; 32] };
        let halves = (Bytes::from(vec![0x11; 65]), Bytes::from(pq.to_vec()));
        Signed::v2(Kind::Answer, (&head, B256::repeat_byte(0x99)), halves, Source::Client)
    };
    let (hybrid, classical) = (line(&[0x22; 3309]), line(&[]));
    client.hold(10, hybrid.clone(), false);
    client.hold(20, hybrid, false);
    client.hold(30, classical.clone(), false);
    assert_eq!(client.held_mut().count(), 1, "a repeat, and the same history with one half, add nothing");
    let mut client = ClientFile::open(dir.join("other.jsonl"), &dir);
    client.hold(10, classical, false);
    client.hold(20, line(&[0x22; 3309]), false);
    assert_eq!(client.held_mut().count(), 2, "the history with both halves is held beside the one with one");
}

#[test]
fn a_poll_reads_at_most_its_bytes_and_its_lines_and_a_line_its_bytes_cut_waits_whole_for_the_next() {
    let dir = crate::test_support::scratch_dir("watch-client-bounds");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("answers.jsonl");
    // Lines that do not parse, ending 10 bytes short of what a poll reads, so the answer after them straddles it.
    let full = "x".repeat(MAX_LINE - 1) + "\n";
    let rest = MAX_SCAN as usize - 10 - full.len() * (MAX_SCAN as usize / MAX_LINE - 1);
    let text = full.repeat(MAX_SCAN as usize / MAX_LINE - 1) + &"x".repeat(rest - 1) + "\n";
    std::fs::write(&path, text + &line("answer", 30, 0xa1) + "\n").unwrap();
    let mut client = ClientFile::open(path.clone(), &dir);
    let batch = client.read_new();
    assert!(batch.lines.is_empty(), "the answer is past the bytes a poll reads");
    client.done(&batch, None);
    assert_eq!(seqs(&client.read_new()), [30], "the next poll reads the answer whole");
    // Short lines that do not parse, more than a poll reads in all.
    std::fs::write(&path, "x\n".repeat(MAX_READ + 10) + &line("answer", 31, 0xb2) + "\n").unwrap();
    let mut client = ClientFile::open(path, &dir);
    let batch = client.read_new();
    assert!(batch.lines.is_empty(), "the answer is past the lines a poll reads");
    client.done(&batch, None);
    assert_eq!(seqs(&client.read_new()), [31]);
}

#[test]
fn the_answers_kept_are_held_by_epoch_and_seq_across_a_restart() {
    let dir = crate::test_support::scratch_dir("watch-answers");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("client.jsonl");
    std::fs::write(&path, format!("{}\n{}\n", line("answer", 10, 0xa1), line("frame", 10, 0xb2))).unwrap();
    let read: Vec<Signed> =
        ClientFile::open(path, &dir).read_new().lines.into_iter().map(|(_, signed)| signed).collect();
    let mut answers = Answers::open(&dir).unwrap();
    for signed in read.iter().cloned().chain(read.iter().cloned()) {
        answers.keep(signed);
    }
    assert_eq!(answers.at(2, 10), read.as_slice(), "each kept once");
    assert_eq!(answers.take_fresh().into_iter().collect::<Vec<_>>(), [(2, 10)]);
    let mut reopened = Answers::open(&dir).unwrap();
    assert_eq!(reopened.at(2, 10), read.as_slice());
    assert_eq!(reopened.take_fresh().into_iter().collect::<Vec<_>>(), [(2, 10)], "fresh once from a start");
    assert_eq!(std::fs::read_to_string(dir.join("answers.jsonl")).unwrap().lines().count(), 2);
}

#[test]
fn the_streams_frames_are_held_one_for_each_history_they_name() {
    let mut frames = Frames::default();
    let frame = |byte: u8, n: u8, pq: &[u8]| {
        let head = engine_wire::Head { epoch: 2, turn: 7, position: 1, seq: 10, prefix: [byte; 32] };
        let halves = (Bytes::from(vec![n; 65]), Bytes::from(pq.to_vec()));
        Signed::v2(Kind::Frame, (&head, B256::repeat_byte(n)), halves, Source::Stream)
    };
    // A head that stands still is named by every chain point on the stream: one is held.
    for n in 0..50 {
        frames.hold(frame(0xa1, n, &[n; 8]));
    }
    frames.hold(frame(0xb2, 1, &[1; 8]));
    assert_eq!(
        frames.at(2, 10).iter().map(|signed| signed.prefix).collect::<Vec<_>>(),
        [Some(B256::repeat_byte(0xa1)), Some(B256::repeat_byte(0xb2))]
    );
    assert!(frames.holds(&frame(0xa1, 99, &[])), "a frame with its ECDSA half alone adds nothing to one with both");
    assert!(!frames.holds(&frame(0xc3, 1, &[1; 8])), "another history is not held");
    assert_eq!(frames.take_fresh().into_iter().collect::<Vec<_>>(), [(2, 10)]);
}

#[test]
fn an_item_is_older_than_held_only_once_as_many_are_held_as_can_be() {
    let at = |seq: u64| {
        let head = engine_wire::Head { epoch: 2, turn: 7, position: 1, seq, prefix: [0xa1; 32] };
        Signed::v2(Kind::Answer, (&head, B256::ZERO), (Bytes::from(vec![1; 65]), Bytes::new()), Source::Client)
    };
    let mut held = Frames::default();
    for seq in 1_000..1_000 + 4_095 {
        held.hold(at(seq));
    }
    assert!(!held.older_than_held(&at(1)), "room is left");
    held.hold(at(5_095));
    assert!(held.older_than_held(&at(999)), "older than all, with none to spare");
    assert!(!held.older_than_held(&at(1_500)) && !held.older_than_held(&at(9_000)));
}

#[test]
fn the_fresh_keys_stay_as_few_as_the_held_ones_however_long_nothing_takes_them() {
    let at = |seq: u64| {
        let head = engine_wire::Head { epoch: 2, turn: 7, position: 1, seq, prefix: [0xa1; 32] };
        Signed::v2(Kind::Frame, (&head, B256::ZERO), (Bytes::from(vec![1; 65]), Bytes::new()), Source::Stream)
    };
    let mut held = Frames::default();
    for seq in 0..10_000 {
        held.hold(at(seq));
    }
    let fresh = held.take_fresh();
    assert_eq!(fresh.len(), 4_096, "the keys let go are fresh no more");
    assert_eq!(fresh.first(), Some(&(2, 10_000 - 4_096)));
}
