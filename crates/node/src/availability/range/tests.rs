use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::tests_support::Log;
use super::*;
use crate::log::points::{POINT_BYTES, root};
use crate::test_support::scratch_dir;

/// A walk from the log's start gives a point after every thousandth command, and the checkpoint's own.
#[test]
fn a_walk_from_the_start_gives_the_points_the_sequencer_signs() {
    let mut log = Log::default();
    log.commands(0..2500, 0);
    let entries = log.checkpoint(2499, None);
    let interval = walk(ok(entries), Start::Genesis, log.target(2499, None), false).unwrap();
    assert_eq!(seqs(&interval.points), [0, 999, 1999, 2499]);
    assert_eq!(interval.points[0].prefix, B256::ZERO, "the first point is the prefix before any command");
    assert_eq!(interval.range(0), Some((0, 999)), "the first range starts at seq zero");
    assert_eq!(interval.range(1), Some((1000, 1999)));
    assert_eq!(interval.range(3), None);
}

/// A walk from the parent's own entry starts its counter there; an entry over a megabyte places a point at once.
#[test]
fn a_walk_from_the_parents_entry_counts_from_it_and_a_large_entry_places_a_point() {
    let mut log = Log::default();
    log.commands(0..11, 0);
    log.checkpoint(10, None);
    log.commands(11..20, 0);
    log.commands(20..21, POINT_BYTES as usize);
    log.commands(21..1501, 0);
    let parent = Some(10);
    let entries = log.checkpoint(1500, parent);
    let start = Start::Checkpoint { seq: 10, prefix: log.prefix(10) };
    let interval = walk(ok(entries), start, log.target(1500, parent), false).unwrap();
    assert_eq!(seqs(&interval.points), [10, 20, 1020, 1500]);
}

/// A parent the log holds no entry for is no point and starts no counter: the walk goes on from the entry before it,
/// and the parent's point is the prefix the log holds at its seq.
#[test]
fn an_unheld_parent_takes_the_prefix_at_its_seq_and_the_counter_from_before_it() {
    let mut log = Log::default();
    log.commands(0..11, 0);
    log.checkpoint(10, None);
    log.commands(11..1701, 0);
    let parent = Some(600);
    let entries = log.checkpoint(1700, parent);
    let start = Start::Checkpoint { seq: 10, prefix: log.prefix(10) };
    let interval = walk(ok(entries), start, log.target(1700, parent), false).unwrap();
    assert_eq!(seqs(&interval.points), [600, 1010, 1700]);
    assert_eq!(interval.points[0].prefix, log.prefix(600));
}

/// A walk whose prefix or points root differs from what the checkpoint entry signs is refused.
#[test]
fn a_walk_that_does_not_reach_the_signed_prefix_or_root_is_refused() {
    let mut log = Log::default();
    log.commands(0..30, 0);
    let entries = log.checkpoint(29, None);
    let (seq, parent, mut v3) = log.target(29, None);
    v3.points = B256::from([9; 32]);
    let error = walk(ok(entries.clone()), Start::Genesis, (seq, parent, v3), false).unwrap_err();
    assert!(error.to_string().contains("points root"), "{error:#}");
    let (seq, parent, mut v3) = log.target(29, None);
    v3.prefix = B256::from([9; 32]);
    let error = walk(ok(entries.clone()), Start::Genesis, (seq, parent, v3), false).unwrap_err();
    assert!(error.to_string().contains("prefix"), "{error:#}");
    let error = walk(ok(entries[..20].to_vec()), Start::Genesis, log.target(29, None), false).unwrap_err();
    assert!(error.to_string().contains("ends before"), "{error:#}");
}

/// From a log on disk: the interval of a checkpoint over its parent's entry and one over the log's start, a range's
/// entries as their identities hash them, and none at a seq the log holds no checkpoint at.
#[test]
fn the_interval_and_a_ranges_entries_read_from_a_log_on_disk() {
    let dir = scratch_dir("availability-range");
    let mut log = Log::default();
    log.commands(0..1200, 0);
    log.checkpoint(1199, None);
    log.commands(1200..2500, 0);
    log.checkpoint(2499, Some(1199));
    log.commands(2500..2510, 0);
    let manifest = log.write(&dir);
    let first = interval(&dir, &manifest, 1199, None).unwrap().unwrap();
    assert_eq!(seqs(&first.points), [0, 999, 1199]);
    let second = interval(&dir, &manifest, 2499, None).unwrap().unwrap();
    assert_eq!(seqs(&second.points), [1199, 2199, 2499]);
    assert!(interval(&dir, &manifest, 2000, None).unwrap().is_none(), "no checkpoint entry there");
    let range = entries_of(&dir, &manifest, &second, 1).unwrap();
    assert_eq!(range.first().map(|entry| entry.seq), Some(2200));
    assert_eq!(range.len(), 300);
    let mut prefix = log.prefix(2199);
    for entry in &range {
        assert!(entry.chunked);
        let identity = identity_of_bytes(&entry.bytes, true);
        prefix = B256::from(extend_command_prefix(prefix.0, identity.digest));
    }
    assert_eq!(prefix, log.prefix(2499), "the range's entries extend the prefix to its end");
}

/// A rebuilt link, which the log holds after the commands since its seq, gives its interval from a walk that stops right
/// after its command, with the points it signs.
#[test]
fn a_rebuilt_links_interval_is_read_from_the_log() {
    let dir = scratch_dir("availability-range-link");
    let mut log = Log::default();
    log.commands(0..1200, 0);
    log.checkpoint(1199, None);
    log.commands(1200..2500, 0);
    log.link(2199, Some(1199));
    let manifest = log.write(&dir);
    let found = interval(&dir, &manifest, 2199, None).unwrap().expect("the link's interval");
    assert_eq!(seqs(&found.points), [1199, 2199]);
    assert_eq!(found.v3.prefix, log.prefix(2199));
    assert!(interval(&dir, &manifest, 2000, None).unwrap().is_none(), "no checkpoint and no link there");
}

/// A link far along a run of rebuilt links walks from the checkpoint entry the run extends, many doubling steps back
/// from its parent, with no bound on how far back that entry stands.
#[test]
fn a_link_far_along_a_run_walks_from_the_entry_the_run_extends() {
    let dir = scratch_dir("availability-range-run");
    let mut log = Log::default();
    log.commands(0..1200, 0);
    log.checkpoint(1199, None);
    log.commands(1200..9000, 0);
    let mut parent = 1199;
    for seq in (2699..=8699).step_by(1500) {
        log.link(seq, Some(parent));
        parent = seq;
    }
    let manifest = log.write(&dir);
    let link = CheckpointParent { has_checkpoint: true, seq: 7199, root: B256::from([7199u64 as u8; 32]) };
    assert_eq!(
        super::start_for(&dir, &manifest, link).unwrap(),
        Start::Checkpoint { seq: 1199, prefix: log.prefix(1199) }
    );
    let found = interval(&dir, &manifest, 8699, None).unwrap().expect("the last link's interval");
    assert_eq!((found.parent.seq, found.v3.prefix), (7199, log.prefix(8699)));
}

/// The step back from an unheld parent has no bound: an entry more than 2^24 commands back, past any run of links a
/// fixed bound would cover, is still where the walk starts, not the log's start.
#[test]
fn the_step_back_from_an_unheld_parent_finds_an_entry_however_far_back() {
    let mut log = Log::default();
    log.commands(0..1200, 0);
    let entries = log.checkpoint(1199, None);
    let parent = CheckpointParent { has_checkpoint: true, seq: (1 << 25) + 7199, root: B256::repeat_byte(1) };
    let mut reads = 0;
    let read = |from: u64| {
        reads += 1;
        let later = entries.clone().into_iter().filter(move |(offset, _)| offset.seq >= from);
        Ok::<_, anyhow::Error>(later.map(Ok))
    };
    let start = super::start_back_from(parent, read).unwrap();
    assert_eq!(start, Start::Checkpoint { seq: 1199, prefix: log.prefix(1199) });
    assert!(reads > 15, "past every step up to 2^24");
}

/// Where the log holds a checkpoint entry an older release signed past the cap and a rebuilt link at the same seq, the
/// interval read for a challenge is the one whose points root the challenge names, and a cut to that seq is refused.
#[test]
fn a_challenges_points_root_picks_the_link_or_the_entry_at_its_seq() {
    let dir = scratch_dir("availability-range-both");
    let mut log = Log::default();
    log.commands(0..1200, 0);
    log.checkpoint(1199, None);
    log.commands(1200..2200, 0);
    log.checkpoint(2199, None);
    let (.., entry) = log.target(2199, None);
    log.commands(2200..2500, 0);
    log.link(2199, Some(1199));
    let manifest = log.write(&dir);
    let LogEntry::Link(link) = &log.entries.last().unwrap().1 else { panic!("the link is the last entry") };
    let linked = link.work.checkpoint.v3.as_ref().unwrap().points;
    assert_ne!(linked, entry.points, "the entry and the link cover other intervals");
    let found = interval(&dir, &manifest, 2199, Some(linked)).unwrap().expect("the link's interval");
    assert_eq!((found.parent.seq, found.v3.points), (1199, linked));
    let found = interval(&dir, &manifest, 2199, Some(entry.points)).unwrap().expect("the entry's interval");
    assert_eq!((found.parent.has_checkpoint, found.v3.points), (false, entry.points));
    // A takeover's cut to that seq and root is refused for the link, though the entry before it shares them.
    let root = |seq: u64| format!("0x{}", hex::encode([seq as u8; 32]));
    assert!(crate::log::truncate::link_at(&dir, 2199, &root(2199)).unwrap(), "the link beside the entry");
    assert!(!crate::log::truncate::link_at(&dir, 1199, &root(1199)).unwrap(), "an entry alone");
    // A last line a crash cut short counts for nothing, and a complete line that does not parse is an error.
    let (_, segment) = crate::log::list_segments(&dir).unwrap().pop().unwrap();
    let mut file = std::fs::OpenOptions::new().append(true).open(&segment).unwrap();
    std::io::Write::write_all(&mut file, b"{\"entry\":\"li").unwrap();
    assert!(!crate::log::truncate::link_at(&dir, 1199, &root(1199)).unwrap(), "past a torn last line");
    std::io::Write::write_all(&mut file, b"\n").unwrap();
    assert!(crate::log::truncate::link_at(&dir, 1199, &root(1199)).is_err(), "a complete line that does not parse");
}

/// The first range a copy lacks counts every checkpoint entry after the parent as a point, a superseded one the vault
/// never took included, as the sequencer places them.
#[test]
fn the_first_missing_range_counts_every_checkpoint_entry_after_the_parent() {
    let dir = scratch_dir("availability-first-missing");
    let mut log = Log::default();
    log.commands(0..11, 0);
    log.checkpoint(10, None);
    log.commands(11..600, 0);
    // Superseded: logged over parent 10, never posted.
    log.checkpoint(599, Some(10));
    log.commands(600..2000, 0);
    let manifest = log.write(&dir);
    // Over parent 10 the points run 10, 599, 1599, 2599: through 1599 the copy holds ranges 0 and 1.
    assert_eq!(first_missing(&dir, &manifest, Some(10), 1599).unwrap(), (2, false));
    // Through 1010 the copy holds the point at 599 alone, the superseded entry's, and no point at 1010.
    assert_eq!(first_missing(&dir, &manifest, Some(10), 1010).unwrap(), (2, true));
    assert_eq!(first_missing(&dir, &manifest, Some(10), 10).unwrap(), (0, false), "nothing after the parent");
}

/// A copy whose last entry is a command with no point at it cannot tell whether a checkpoint entry follows, so it
/// counts one: the index names the range after it, which the copy lacks too, never one it holds.
#[test]
fn the_first_missing_range_counts_a_point_a_checkpoint_entry_the_copy_lacks_may_place() {
    let dir = scratch_dir("availability-first-missing-unsure");
    let mut log = Log::default();
    log.commands(0..11, 0);
    log.checkpoint(10, None);
    log.commands(11..600, 0);
    log.checkpoint(599, Some(10));
    log.commands(600..700, 0);
    let held = log.write(&dir);
    assert_eq!(first_missing(&dir, &held, Some(10), 599).unwrap(), (1, false), "the checkpoint entry at 599 is held");
    assert_eq!(first_missing(&dir, &held, Some(10), 650).unwrap(), (2, true), "a point may yet fall at 650");
    let short = scratch_dir("availability-first-missing-short");
    let at =
        log.entries.iter().position(|(offset, entry)| offset.seq == 599 && matches!(entry, LogEntry::Checkpoint(_)));
    let copy = Log { entries: log.entries[..at.unwrap()].to_vec(), ..Log::default() };
    let lacking = copy.write(&short);
    assert_eq!(first_missing(&short, &lacking, Some(10), 599).unwrap(), (1, true), "the entry at 599 may follow");
}

/// The availability range vector, `contracts/test/fixtures/availability-range.json`, which Foundry's
/// `AvailabilityVector.t.sol` publishes through `Availability`: a checkpoint's points over commands sealed in the v2
/// format, one larger than two 64 KiB chunks, and one in the v1 format, which hashes whole. Its entries, prefixes and
/// points are the node's own.
#[test]
fn the_availability_vector_is_the_nodes_range() {
    let written: Value = serde_json::from_str(&std::fs::read_to_string(vector_path()).unwrap()).unwrap();
    assert_eq!(written, vector(), "run write_the_availability_vector to write it again");
}

#[test]
#[ignore = "writes contracts/test/fixtures/availability-range.json"]
fn write_the_availability_vector() {
    std::fs::write(vector_path(), serde_json::to_string_pretty(&vector()).unwrap() + "\n").unwrap();
}

// ── Helpers ──

fn ok(entries: Vec<(Offset, LogEntry)>) -> impl Iterator<Item = anyhow::Result<(Offset, LogEntry)>> {
    entries.into_iter().map(Ok)
}

fn seqs(points: &[Point]) -> Vec<u64> {
    points.iter().map(|point| point.seq).collect()
}

/// The vector: commands 0 to 24, the one at 7 larger than two chunks and the one at 12 in the v1 format, with a
/// checkpoint at 24 and points after 9 and 19 besides its own and the start.
fn vector() -> Value {
    let mut log = Log { v1: vec![12], ..Log::default() };
    log.commands(0..7, 0);
    log.commands(7..8, 2 * crate::log::COMMAND_CHUNK + 333);
    log.commands(8..25, 0);
    let (_, _, v3) = log.target(24, None);
    let points = [(0, B256::ZERO), (9, log.prefix(9)), (19, log.prefix(19)), (24, log.prefix(24))];
    let point_list: Vec<Point> = points.iter().map(|(seq, prefix)| Point { seq: *seq, prefix: *prefix }).collect();
    let entries: Vec<Value> = log
        .entries
        .iter()
        .filter_map(|(_, entry)| match entry {
            LogEntry::Command(command) => {
                let (bytes, chunked) = canonical_entry(command).unwrap();
                Some(json!({ "bytes": format!("0x{}", hex::encode(bytes)), "chunked": chunked }))
            }
            _ => None,
        })
        .collect();
    json!({
        "entries": entries,
        "points": point_list
            .iter()
            .map(|point| json!({ "seq": point.seq, "prefix": format!("{:#x}", point.prefix) }))
            .collect::<Vec<_>>(),
        "pointsRoot": format!("{:#x}", root(&point_list)),
        "prefix": format!("{:#x}", v3.prefix),
    })
}

fn vector_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/test/fixtures/availability-range.json")
}

/// A read for a checkpoint the log holds only with another points root, or holds none of, goes on from the last entry it
/// read: a second read of the same log takes no entry, and one of a log that has grown takes only what was appended. A
/// link with the wanted points root, appended later, is found.
#[test]
fn a_read_for_a_checkpoint_goes_on_from_the_last_entry_it_read() {
    let mut log = Log::default();
    log.commands(0..1200, 0);
    let first = log.checkpoint(1199, None);
    let wrong = B256::repeat_byte(0x77);

    let mut other = Scanned::default();
    assert_eq!(holds_in(ok(first.clone()), 1199, wrong, &mut other).unwrap(), Some(false), "another points root");
    assert_eq!(other.entries, first.len() as u64, "the first read takes the whole log");
    assert_eq!(holds_in(ok(first.clone()), 1199, wrong, &mut other).unwrap(), Some(false));
    assert_eq!(other.entries, first.len() as u64, "a log that has not grown is not read again");

    log.commands(1200..1210, 0);
    log.link(1209, Some(1199));
    let grown = log.entries.clone();
    let Some((_, LogEntry::Link(link))) = grown.last() else { panic!("the link is the newest entry") };
    let wanted = link.work.checkpoint.v3.as_ref().expect("a v3 link").points;

    let mut scanned = Scanned::default();
    assert_eq!(holds_in(ok(first.clone()), 1209, wanted, &mut scanned).unwrap(), None, "no checkpoint there yet");
    assert_eq!(holds_in(ok(first.clone()), 1209, wanted, &mut scanned).unwrap(), None);
    assert_eq!(scanned.entries, first.len() as u64, "a log that has not grown is not read again");
    assert_eq!(holds_in(ok(grown.clone()), 1209, wanted, &mut scanned).unwrap(), Some(true), "the link, logged later");
    assert_eq!(scanned.entries, grown.len() as u64, "only the entries appended since are read");
    assert_eq!(holds_in(ok(grown.clone()), 1199, wrong, &mut other).unwrap(), Some(false));
    assert_eq!(other.entries, grown.len() as u64, "the read of the other checkpoint took the appended entries alone");
}
