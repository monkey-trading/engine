//! A client's lines that memory alone holds: the place kept in the client's file stays before the oldest of them, so a
//! restart before another history meets one reads it again; a line read before the copy reaches its seq is judged
//! again as the copy advances, written once the copy holds another history there or passes it without keeping its
//! link, and held while it agrees, even once the copy is past keeping its link; a line the copy can never judge is
//! written at once; memory letting a line go, or the file cut short, writes the lines the copy never agreed with; and a
//! line held blocks none of those after it, the place moving on once it is written or let go.

use alloy::primitives::B256;

use super::client_checks::{copy_tip, record, take};
use super::poll::{config, ticks, watcher};
use super::prove::{Proving, observed, prover};
use crate::log::{LogEntry, Offset, offset_of};
use crate::sequencer::replay::RETAINED_LINKS;
use crate::tee::EnclaveKey;
use crate::test_support::{log_entries, scratch_dir};
use crate::watch::Watcher;
use crate::watch::client::{ClientFile, ClientRecord};
use crate::watch::prove::artefact::{Kind, Signed, Source};

/// The client's lines `evidence/answers.jsonl` in `dir` holds, by the prefix each names.
fn written(dir: &std::path::Path) -> Vec<Option<B256>> {
    let text = std::fs::read_to_string(dir.join("evidence/answers.jsonl")).unwrap_or_default();
    let kept = text.lines().filter_map(|line| serde_json::from_str::<Signed>(line).ok());
    kept.filter(|signed| signed.source == Source::Client).map(|signed| signed.prefix).collect()
}

/// A copy of the log in `operator` as it stands, in `dir`.
fn copied_log(operator: &std::path::Path, dir: &std::path::Path) -> std::path::PathBuf {
    let copy = dir.join("copy-log");
    std::fs::create_dir_all(&copy).unwrap();
    for file in std::fs::read_dir(operator).unwrap().map(Result::unwrap) {
        if file.file_type().unwrap().is_file() {
            std::fs::copy(file.path(), copy.join(file.file_name())).unwrap();
        }
    }
    copy
}

/// Has `watcher`'s copy take `operator`'s entries past its head, as following the operator does.
fn advance(watcher: &mut Watcher<'_, Proving>, operator: &std::path::Path) {
    let follower = watcher.following.follower().unwrap();
    let after = follower.head().unwrap();
    let (mut previous, mut tail) = (None, Vec::new());
    for entry in log_entries(operator) {
        let offset: Offset = offset_of(previous, &entry).unwrap();
        previous = Some(offset);
        if offset > after {
            tail.extend(serde_json::to_vec::<LogEntry>(&entry).unwrap());
            tail.push(b'\n');
        }
    }
    assert!(follower.take_tail(after, &tail).unwrap() > 0);
}

/// The seqs of the lines a restart reads first from the client's file at `path`, by the place kept in `dir`.
fn unread(path: &std::path::Path, dir: &std::path::Path) -> Vec<u64> {
    ClientFile::open(path.to_path_buf(), dir).read_new().lines.iter().map(|(_, signed)| signed.seq).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_line_memory_holds_is_read_again_by_a_restart_before_another_history_meets_it() {
    let (operator, dir) = (scratch_dir("watch-held-restart-operator"), scratch_dir("watch-held-restart-data"));
    ticks(&operator, 2).await;
    let (tip, link) = copy_tip(&operator);
    let cfg = config(&dir);
    let path = dir.join("client.jsonl");
    let key = EnclaveKey::test_key();
    let published = record(&key, "answer", tip, link.0, true);
    std::fs::write(&path, published.clone() + "\n").unwrap();
    {
        let mut watcher = watcher(&cfg, &operator, Proving::new(observed(None), true), 0);
        watcher.prover = Some(prover(&cfg));
        watcher.client = Some(ClientFile::open(path.clone(), &dir));
        watcher.prove(&observed(None)).await.unwrap();
        assert_eq!(watcher.frames.at(1, tip).len(), 1, "the published answer is held in memory");
        assert!(written(&dir).is_empty(), "and not written");
    }
    assert_eq!(unread(&path, &dir), [tip], "the place kept stays before it");
    // After a restart, the client shows another history at the seq.
    std::fs::write(&path, published + "\n" + &record(&key, "answer", tip, [0x6d; 32], true) + "\n").unwrap();
    let mut watcher = watcher(&cfg, &operator, Proving::new(observed(None), true), 0);
    watcher.prover = Some(prover(&cfg));
    watcher.client = Some(ClientFile::open(path.clone(), &dir));
    watcher.prove(&observed(None)).await.unwrap();
    let forged = B256::repeat_byte(0x6d);
    assert_eq!(written(&dir), [Some(link), Some(forged)], "the published side is read again and written first");
    assert!(unread(&path, &dir).is_empty(), "and the place passes both once they are written");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_line_read_before_the_copy_reaches_its_seq_is_judged_again_as_the_copy_advances_or_written_if_it_never_can() {
    let (operator, dir) = (scratch_dir("watch-held-advance-operator"), scratch_dir("watch-held-advance-data"));
    ticks(&operator, 2).await;
    let copy = copied_log(&operator, &dir);
    // Past what the copy keeps the links of, once it takes the operator's entries.
    ticks(&operator, RETAINED_LINKS + 40).await;
    let (copied, _) = copy_tip(&copy);
    let (tip, link) = copy_tip(&operator);
    assert!(tip > copied + 1 + RETAINED_LINKS as u64, "the operator's log runs past the copy");
    let cfg = config(&dir);
    let mut watcher = watcher(&cfg, &copy, Proving::new(observed(None), true), 0);
    watcher.prover = Some(prover(&cfg));
    let path = dir.join("client.jsonl");
    watcher.client = Some(ClientFile::open(path.clone(), &dir));
    let key = EnclaveKey::test_key();
    // A forged answer just past the copy's tip, the same history again under a signature nothing checks, as memory
    // holds it already, a forged answer and the published one at the operator's tip.
    let forged = record(&key, "answer", copied + 1, [0x6d; 32], true);
    let mut unchecked: serde_json::Value = serde_json::from_str(&forged).unwrap();
    unchecked["signature"] = format!("0x{}", "22".repeat(65)).into();
    let lines = [
        forged,
        unchecked.to_string(),
        record(&key, "answer", tip - 1, [0x6c; 32], true),
        record(&key, "answer", tip, link.0, true),
    ];
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
    watcher.prove(&observed(None)).await.unwrap();
    assert!(written(&dir).is_empty(), "the copy cannot judge any yet, so all are held");
    assert_eq!(unread(&path, &dir), [copied + 1, copied + 1, tip - 1, tip]);

    advance(&mut watcher, &operator);
    watcher.prove(&observed(None)).await.unwrap();
    let forged = |byte| Some(B256::repeat_byte(byte));
    // The first forged answer is behind what the copy keeps the links of, which no poll saw; the copy contradicts
    // the second.
    assert_eq!(written(&dir), [forged(0x6d), forged(0x6c)], "both forged answers are written");
    let text = std::fs::read_to_string(dir.join("evidence/answers.jsonl")).unwrap();
    assert!(!text.contains(&"22".repeat(65)), "only the line that was checked: {text}");
    assert_eq!(watcher.frames.at(1, tip).len(), 1, "the copy agrees with the published one, still held");
    assert_eq!(unread(&path, &dir), [tip], "the place kept moves on to the line still held");

    // A line read at a seq the copy has passed without keeping its link is written at once.
    let late = record(&key, "answer", copied + 2, [0x6b; 32], true);
    std::fs::write(&path, lines.join("\n") + "\n" + &late + "\n").unwrap();
    watcher.prove(&observed(None)).await.unwrap();
    assert_eq!(written(&dir), [forged(0x6d), forged(0x6c), forged(0x6b)]);
    assert_eq!(unread(&path, &dir)[0], tip, "the place kept stays before the line still held");

    // The copy moves past what it keeps the links of beyond the line a poll saw it agree with, which stays held.
    ticks(&operator, RETAINED_LINKS + 40).await;
    advance(&mut watcher, &operator);
    assert!(watcher.following.follower().unwrap().replica().link_at(tip).is_none(), "no link is kept at its seq");
    watcher.prove(&observed(None)).await.unwrap();
    let all = [forged(0x6d), forged(0x6c), forged(0x6b)];
    assert_eq!(written(&dir), all, "the line the copy agreed with is not written");
    assert_eq!(watcher.frames.at(1, tip).len(), 1, "and stays held");
    assert_eq!(unread(&path, &dir)[0], tip, "holding the place");

    // A restart reads it again and holds it as the copy agreed with it, though the copy can no longer judge it.
    drop(watcher);
    let mut watcher = super::poll::watcher(&cfg, &copy, Proving::new(observed(None), true), 0);
    watcher.prover = Some(prover(&cfg));
    watcher.client = Some(ClientFile::open(path.clone(), &dir));
    watcher.prove(&observed(None)).await.unwrap();
    assert_eq!(written(&dir), all, "a restart writes nothing the copy agreed with");
    assert_eq!(watcher.frames.at(1, tip).len(), 1, "it is held again");
    assert_eq!(unread(&path, &dir)[0], tip, "holding the place");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_line_held_ahead_of_the_copy_that_it_passed_unjudged_before_a_restart_is_written_after_it() {
    let (operator, dir) = (scratch_dir("watch-held-unjudged-operator"), scratch_dir("watch-held-unjudged-data"));
    ticks(&operator, 2).await;
    let copy = copied_log(&operator, &dir);
    ticks(&operator, RETAINED_LINKS + 40).await;
    let (copied, _) = copy_tip(&copy);
    let cfg = config(&dir);
    let path = dir.join("client.jsonl");
    std::fs::write(&path, record(&EnclaveKey::test_key(), "answer", copied + 1, [0x6d; 32], true) + "\n").unwrap();
    let mut watcher = watcher(&cfg, &copy, Proving::new(observed(None), true), 0);
    watcher.prover = Some(prover(&cfg));
    watcher.client = Some(ClientFile::open(path.clone(), &dir));
    watcher.prove(&observed(None)).await.unwrap();
    assert!(written(&dir).is_empty(), "the forged answer is ahead of the copy, held");
    // The copy passes it, past keeping its link, and the watcher stops before a poll judges it.
    advance(&mut watcher, &operator);
    drop(watcher);
    let mut watcher = super::poll::watcher(&cfg, &copy, Proving::new(observed(None), true), 0);
    watcher.prover = Some(prover(&cfg));
    watcher.client = Some(ClientFile::open(path.clone(), &dir));
    watcher.prove(&observed(None)).await.unwrap();
    assert_eq!(written(&dir), [Some(B256::repeat_byte(0x6d))], "read again, it is written as never judged");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_line_the_copy_reached_before_its_file_was_cut_short_is_let_go_unwritten() {
    let (operator, dir) = (scratch_dir("watch-held-orphan-operator"), scratch_dir("watch-held-orphan-data"));
    ticks(&operator, 2).await;
    let copy = copied_log(&operator, &dir);
    ticks(&operator, 3).await;
    let (tip, link) = copy_tip(&operator);
    let cfg = config(&dir);
    let mut watcher = watcher(&cfg, &copy, Proving::new(observed(None), true), 0);
    watcher.prover = Some(prover(&cfg));
    let path = dir.join("client.jsonl");
    let mut client = ClientFile::open(path.clone(), &dir);
    std::fs::write(&path, record(&EnclaveKey::test_key(), "answer", tip, link.0, true) + "\n").unwrap();
    take(&mut watcher, &mut client).await;
    assert_eq!(unread(&path, &dir), [tip], "the published answer is ahead of the copy, held");
    // The copy reaches it, and the client empties the file before a poll sees the copy agree.
    advance(&mut watcher, &operator);
    std::fs::write(&path, "").unwrap();
    take(&mut watcher, &mut client).await;
    assert!(written(&dir).is_empty(), "the copy agrees with it, so it is let go unwritten");
    assert!(client.orphans_mut().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn memory_letting_a_line_go_writes_it_unless_the_copy_agreed_with_it_and_frees_the_place() {
    let (operator, dir) = (scratch_dir("watch-held-evict-operator"), scratch_dir("watch-held-evict-data"));
    ticks(&operator, 2).await;
    let (tip, link) = copy_tip(&operator);
    let cfg = config(&dir);
    let mut watcher = watcher(&cfg, &operator, Proving::new(observed(None), true), 0);
    watcher.prover = Some(prover(&cfg));
    let path = dir.join("client.jsonl");
    let mut client = ClientFile::open(path.clone(), &dir);
    let key = EnclaveKey::test_key();
    // The published answer at the tip, which the copy agrees with, and a forged one past it, which it has not reached.
    let published = record(&key, "answer", tip, link.0, true);
    let lines = [published.clone(), record(&key, "answer", tip + 5, [0x6d; 32], true)];
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
    take(&mut watcher, &mut client).await;
    assert_eq!(unread(&path, &dir), [tip, tip + 5], "both are held, and hold the place");
    // As many newer histories as memory holds, from the stream.
    let line = serde_json::from_str::<ClientRecord>(&published).unwrap().signed();
    let frame = Signed { kind: Kind::Frame, source: Source::Stream, ..line.clone() };
    for n in 10..10 + 4_096 {
        watcher.frames.hold(Signed { seq: tip + n, ..frame.clone() });
    }
    assert!(!watcher.frames.holds(&line), "memory let both histories go");
    take(&mut watcher, &mut client).await;
    assert_eq!(written(&dir), [Some(B256::repeat_byte(0x6d))], "the line the copy never judged is written");
    assert!(unread(&path, &dir).is_empty(), "and the place passes both");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_line_memory_lets_go_in_the_poll_that_reads_another_is_held_until_the_next_writes_it() {
    let (operator, dir) = (scratch_dir("watch-held-own-operator"), scratch_dir("watch-held-own-data"));
    ticks(&operator, 2).await;
    let (tip, _) = copy_tip(&operator);
    let cfg = config(&dir);
    let mut watcher = watcher(&cfg, &operator, Proving::new(observed(None), true), 0);
    watcher.prover = Some(prover(&cfg));
    let path = dir.join("client.jsonl");
    let mut client = ClientFile::open(path.clone(), &dir);
    let key = EnclaveKey::test_key();
    let forged = record(&key, "answer", tip + 5, [0x6d; 32], true);
    std::fs::write(&path, forged.clone() + "\n").unwrap();
    take(&mut watcher, &mut client).await;
    // Memory full: the forged answer and 4,095 newer histories from the stream.
    let line = serde_json::from_str::<ClientRecord>(&forged).unwrap().signed();
    let frame = Signed { kind: Kind::Frame, source: Source::Stream, ..line.clone() };
    for n in 10..10 + 4_095 {
        watcher.frames.hold(Signed { seq: tip + n, ..frame.clone() });
    }
    assert!(watcher.frames.holds(&line));
    // The next poll reads a line whose hold lets the forged answer go.
    let next = record(&key, "answer", tip + 9_000, [0x6e; 32], true);
    std::fs::write(&path, forged + "\n" + &next + "\n").unwrap();
    take(&mut watcher, &mut client).await;
    assert!(!watcher.frames.holds(&line), "memory let it go in that poll");
    assert!(written(&dir).is_empty());
    assert_eq!(unread(&path, &dir)[0], tip + 5, "it still holds the place");
    take(&mut watcher, &mut client).await;
    assert_eq!(written(&dir), [Some(B256::repeat_byte(0x6d))], "the next poll writes it");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_cut_short_writes_the_lines_held_from_it_that_the_copy_never_agreed_with() {
    let (operator, dir) = (scratch_dir("watch-held-cut-operator"), scratch_dir("watch-held-cut-data"));
    ticks(&operator, 2).await;
    let (tip, link) = copy_tip(&operator);
    let cfg = config(&dir);
    let mut watcher = watcher(&cfg, &operator, Proving::new(observed(None), true), 0);
    watcher.prover = Some(prover(&cfg));
    let path = dir.join("client.jsonl");
    let mut client = ClientFile::open(path.clone(), &dir);
    let key = EnclaveKey::test_key();
    let published = record(&key, "answer", tip, link.0, true);
    let lines = [record(&key, "answer", tip + 5, [0x6d; 32], true), published.clone()];
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
    take(&mut watcher, &mut client).await;
    assert!(written(&dir).is_empty(), "both are held");
    // The client starts the file again, with the published answer alone.
    std::fs::write(&path, published + "\n").unwrap();
    take(&mut watcher, &mut client).await;
    assert_eq!(written(&dir), [Some(B256::repeat_byte(0x6d))], "the line the copy never judged is written");
    assert_eq!(unread(&path, &dir), [tip], "the new file's line holds its place");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_line_memory_holds_blocks_none_after_it_and_the_place_moves_on_once_it_is_written() {
    let (operator, dir) = (scratch_dir("watch-held-behind-operator"), scratch_dir("watch-held-behind-data"));
    ticks(&operator, 2).await;
    let (tip, link) = copy_tip(&operator);
    let cfg = config(&dir);
    let mut watcher = watcher(&cfg, &operator, Proving::new(observed(None), true), 0);
    watcher.prover = Some(prover(&cfg));
    let path = dir.join("client.jsonl");
    watcher.client = Some(ClientFile::open(path.clone(), &dir));
    let key = EnclaveKey::test_key();
    // The published answer at the tip, held; a forged one before it, which the copy contradicts; one past the tip.
    let lines = [
        record(&key, "answer", tip, link.0, true),
        record(&key, "answer", tip - 1, [0x6d; 32], true),
        record(&key, "answer", tip + 50, [0x77; 32], true),
    ];
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
    watcher.prove(&observed(None)).await.unwrap();
    assert_eq!(written(&dir), [Some(B256::repeat_byte(0x6d))], "the line behind the held one is written in the poll");
    assert_eq!(watcher.frames.at(1, tip + 50).len(), 1, "and the last held");
    assert_eq!(unread(&path, &dir), [tip, tip - 1, tip + 50], "the place kept stays before the first held");

    // Another history at the first line's seq writes it, and the place moves on to the next line held.
    let forged = record(&key, "answer", tip, [0x6e; 32], true);
    std::fs::write(&path, lines.join("\n") + "\n" + &forged + "\n").unwrap();
    watcher.prove(&observed(None)).await.unwrap();
    let expected = [Some(B256::repeat_byte(0x6d)), Some(link), Some(B256::repeat_byte(0x6e))];
    assert_eq!(written(&dir), expected, "the held side first, then the line that meets it");
    assert_eq!(unread(&path, &dir)[0], tip + 50, "the place kept passes the line written");
}
