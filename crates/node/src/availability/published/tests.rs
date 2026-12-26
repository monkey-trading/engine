use alloy::primitives::FixedBytes;

use super::*;
use crate::availability::bounds::bounds;
use crate::availability::chain::{Bounds, publish_call};
use crate::availability::pieces::{CALL_PIECES, Place, calls_from};
use crate::availability::range::RangeEntry;
use crate::availability::range::tests_support::OwnLog;
use crate::test_support::scratch_dir;

/// The publisher's calls of range `index` from its first command, then the range's entries and the bounded challenge.
fn published(own: &OwnLog, index: usize) -> (Vec<Vec<u8>>, Vec<RangeEntry>, Challenge) {
    let range = own.range(index);
    let mut challenge = own.challenge(index as u32);
    apply(&mut challenge, &bounds(&own.interval.points, index).unwrap());
    let calls = calls_from(&range, Place { seq: range[0].seq, chunks: 0 }, CALL_PIECES).unwrap();
    (calls.into_iter().map(|call| publish_call(1, call)).collect(), range, challenge)
}

fn apply(challenge: &mut Challenge, bounds: &Bounds) {
    let start = &bounds.start;
    challenge.firstSeq = if start.seq == 0 && start.prefix == FixedBytes::ZERO { 0 } else { start.seq + 1 };
    (challenge.endSeq, challenge.startPrefix, challenge.endPrefix, challenge.bounded) =
        (bounds.end.seq, start.prefix, bounds.end.prefix, true);
}

fn commands(range: &[RangeEntry]) -> Vec<CommandEntry> {
    range.iter().map(|entry| serde_json::from_slice(&entry.bytes).unwrap()).collect()
}

#[test]
fn a_standing_publication_reads_back_as_the_ranges_commands() {
    let own = OwnLog::write("published-read-back");
    let (inputs, range, challenge) = published(&own, 1);
    let read = read_back(1, &challenge, &inputs).unwrap();
    assert_eq!(read.first_seq, 2200);
    assert_eq!(read.last_seq(), 2499);
    assert_eq!(read.entries, commands(&range));
    assert_eq!(read.at(2300), Some(&commands(&range)[100]));
    assert_eq!(read.at(2199), None);
}

/// A publication of other bytes is discarded as the contract discards it, a call for another challenge and a call the
/// contract would refuse change nothing, and the next publication that stands is the range.
#[test]
fn a_discarded_publication_a_foreign_call_and_a_refused_call_are_passed_over() {
    let own = OwnLog::write("published-passed-over");
    let (good, range, challenge) = published(&own, 1);
    let mut forged = range.clone();
    forged[5].bytes = forged[4].bytes.clone();
    let forged: Vec<Vec<u8>> = calls_from(&forged, Place { seq: 2200, chunks: 0 }, CALL_PIECES)
        .unwrap()
        .into_iter()
        .map(|call| publish_call(1, call))
        .collect();
    let foreign = publish_call(2, calls_from(&range, Place { seq: 2200, chunks: 0 }, CALL_PIECES).unwrap().remove(0));
    // The whole range and a piece after it, in one call, which the contract refuses.
    let mut trailing = calls_from(&range, Place { seq: 2200, chunks: 0 }, CALL_PIECES).unwrap().concat();
    trailing.extend_from_slice(&[0x01, 0, 0, 1, b'}']);
    let mut inputs = vec![foreign, publish_call(1, trailing)];
    inputs.extend(forged);
    inputs.extend(good);
    let read = read_back(1, &challenge, &inputs).unwrap();
    assert_eq!(read.entries, commands(&range));
}

/// A call the contract refuses after some of its pieces would end entries changes nothing, whatever stood before it,
/// and the calls after it go on from where the publication stood; so does one with a piece past the range's end.
#[test]
fn a_call_refused_after_it_ended_entries_changes_nothing() {
    let own = OwnLog::write("published-refused-midway");
    let (_, range, challenge) = published(&own, 1);
    let calls = calls_from(&range, Place { seq: 2200, chunks: 0 }, 8 * 1024).unwrap();
    assert!(calls.len() >= 3, "a range of several calls");
    // The second call's pieces, then a chunk that is not its entry's last and not 64 KiB, which the contract refuses.
    let mut refused = calls[1].clone();
    refused.extend_from_slice(&[0x00, 0, 0, 1, b'x']);
    let mut past_the_end = calls[1..].concat();
    past_the_end.extend_from_slice(&[0x03, 0, 0, 1, b'}']);
    let mut inputs = vec![publish_call(1, calls[0].clone()), publish_call(1, refused), publish_call(1, past_the_end)];
    inputs.extend(calls[1..].iter().map(|call| publish_call(1, call.clone())));
    assert_eq!(read_back(1, &challenge, &inputs).unwrap().entries, commands(&range));
}

#[test]
fn no_standing_publication_or_an_entry_that_is_not_its_command_is_refused() {
    let own = OwnLog::write("published-refused");
    let (inputs, _, challenge) = published(&own, 1);
    let error = read_back(1, &challenge, &inputs[..inputs.len() - 1]).unwrap_err();
    assert!(error.to_string().contains("no publication"), "{error:#}");
    // A range whose committed bytes are not a command at its seq: framing aside, it does not parse.
    let entries = vec![br#"{"seq":5,"ts":1,"cmd":{"type":"nothing"}}"#.to_vec()];
    let error = parsed(5, entries, Origin::of(&own.challenge(1))).unwrap_err();
    assert!(error.to_string().contains("does not parse"), "{error:#}");
    assert_eq!(error.downcast_ref::<Unparsable>().map(|e| e.seq), Some(5), "an entry that is not its command");
    let tick = commands(&own.range(1))[0].clone();
    let bytes = canonical_entry(&tick).unwrap().0;
    let error = parsed(tick.sequenced.seq + 1, vec![bytes], Origin::of(&own.challenge(1))).unwrap_err();
    assert!(error.to_string().contains("names seq"), "{error:#}");
}

/// The files a watcher keeps read back as the ranges, and a log checks against them: one that holds the published
/// commands passes, and one with another command at a published seq is refused, naming the seq.
#[test]
fn a_log_is_checked_against_the_published_ranges_it_holds() {
    let own = OwnLog::write("published-check");
    let (inputs, range, challenge) = published(&own, 1);
    let read = read_back(1, &challenge, &inputs).unwrap();
    let dir = scratch_dir("published-check-files");
    read.write(&dir).unwrap();
    assert_eq!(read.origin, Origin::of(&challenge), "the range keeps the posting it was published for");
    assert_eq!(read_dir(&dir).unwrap(), vec![read.clone()]);
    assert!(!dir.join(read.file_name()).with_extension("staged").exists(), "nothing staged is left behind");
    assert_eq!(check_log(&own.dir, &dir).unwrap(), range.len(), "the log on disk holds the published commands");
    let mut log: Vec<LogEntry> = commands(&own.range(0)).into_iter().map(LogEntry::Command).collect();
    log.extend(commands(&range).into_iter().map(LogEntry::Command));
    let LogEntry::Command(command) = &mut log[1000 + 50] else { unreachable!() };
    command.sequenced.ts += 1;
    let seq = command.sequenced.seq;
    let mut checker = Checker::new(read_dir(&dir).unwrap());
    let error = log.iter().try_for_each(|entry| checker.check(entry)).unwrap_err();
    assert!(error.to_string().contains(&format!("seq {seq}")), "{error:#}");
}

/// A range keeps the posting it was published for in its file's name, and a file whose name gives another range, or
/// no origin, is refused rather than taken as another posting's.
#[test]
fn a_kept_range_names_its_posting_and_a_file_named_otherwise_is_refused() {
    let own = OwnLog::write("published-origin");
    let (inputs, _, challenge) = published(&own, 1);
    let read = read_back(1, &challenge, &inputs).unwrap();
    let points = hex::encode(challenge.points.0);
    assert_eq!(read.file_name(), format!("2200-2499-{}-{}-{points}-1.jsonl", challenge.seq, challenge.postedAt));
    let dir = scratch_dir("published-origin-files");
    read.write(&dir).unwrap();
    let renamed = dir.join(format!("2200-2499-{}-{}-{points}-1.jsonl", challenge.seq + 1, challenge.postedAt));
    std::fs::rename(dir.join(read.file_name()), &renamed).unwrap();
    let held = read_dir(&dir).unwrap();
    assert_eq!(held[0].origin.seq, challenge.seq + 1, "the name gives the origin");
    std::fs::rename(&renamed, dir.join("2200-2400-1-1-00-1.jsonl")).unwrap();
    assert!(read_dir(&dir).is_err(), "a name that gives another range or no origin is refused");
    let ranges = Ranges::default();
    ranges.add(read.clone());
    ranges.add(read.clone());
    assert_eq!(ranges.origins(), vec![read.origin]);
    assert!(ranges.holds(2200, read.origin));
    assert_eq!(ranges.retire(read.origin), vec![read.clone()]);
    assert!(ranges.at(2300).is_none(), "a retired range binds nothing");
}
