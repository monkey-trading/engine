//! A replay that takes the commands a log lacks from ranges published on chain: through a gap whose edge stood at a
//! checkpoint entry the log lacks, the next command chaining from that checkpoint's link, or at none, the next chaining
//! from the gap's last command; a command that chains from neither is refused.

use engine_core::eip712::B256;
use engine_core::types::AccountId;

use super::run_ends_tests::{ticks, written};
use crate::availability::published::{Origin, Published};
use crate::log::{CheckpointDomain, CommandEntry, LogEntry, SealChecks};
use crate::sequencer::replay::{Gap, replay_path_filling, replay_path_with_attested_expecting};
use crate::sequencer::{Identities, Replayed};
use crate::tee::EnclaveKey;

const DOMAIN: CheckpointDomain = CheckpointDomain { chain_id: 31337, vault: AccountId([7; 20]) };

/// Ten sealed ticks with checkpoints after seqs 3 and 7.
fn log() -> Vec<LogEntry> {
    let key = EnclaveKey::test_key();
    ticks(10, &[3, 7], |_| Some((&key, DOMAIN)))
}

/// The commands of `entries` from `first` through `last`, as a range published on chain holds them.
fn published(entries: &[LogEntry], first: u64, last: u64) -> Published {
    let commands: Vec<CommandEntry> = entries
        .iter()
        .filter_map(|entry| match entry {
            LogEntry::Command(command) if (first..=last).contains(&command.sequenced.seq) => Some(command.clone()),
            _ => None,
        })
        .collect();
    let origin = Origin { seq: last, posted_at: 1, points: B256::repeat_byte(1) };
    Published { first_seq: first, entries: commands, origin, challenge: 1 }
}

/// `entries` without anything at the seqs `first` through `last`, a checkpoint entry at `last` included, and without
/// the checkpoint entry at `first - 1` when `before` says so: what a log whose operator withheld those seqs holds.
fn lacking(entries: &[LogEntry], (first, last): (u64, u64), before: bool) -> Vec<LogEntry> {
    let seq_of = |entry: &LogEntry| match entry {
        LogEntry::Command(command) => Some(command.sequenced.seq),
        LogEntry::Checkpoint(checkpoint) => Some(checkpoint.seq),
        _ => None,
    };
    let dropped = |entry: &LogEntry| {
        seq_of(entry).is_some_and(|seq| {
            (first..=last).contains(&seq) || (before && matches!(entry, LogEntry::Checkpoint(_)) && seq + 1 == first)
        })
    };
    entries.iter().filter(|entry| !dropped(entry)).cloned().collect()
}

/// The replay of `entries`, written under `label`, filling from `ranges`.
fn replayed(label: &str, entries: &[LogEntry], ranges: Vec<Published>) -> anyhow::Result<Replayed> {
    let signer = Some(AccountId(EnclaveKey::test_key().address()));
    let dir = written(label, entries);
    replay_path_filling(&dir, Some(DOMAIN), signer, SealChecks::RunEnds, &Identities::new(), ranges)
}

/// A gap through a checkpoint entry the log lacks: the command after it chains from that checkpoint's link, which the
/// replay takes, naming the checkpoint, and it replays to the same state as the whole log.
#[test]
fn a_gap_ending_where_a_checkpoint_entry_stood_goes_on_from_that_checkpoints_link() {
    let entries = log();
    let mut whole = replayed("gap-whole", &entries, Vec::new()).unwrap();
    let mut filled =
        replayed("gap-checkpoint", &lacking(&entries, (4, 7), false), vec![published(&entries, 4, 7)]).unwrap();
    assert_eq!(filled.engine.state_root(), whole.engine.state_root());
    assert_eq!(filled.gaps, [Gap { first: 4, last: 7, checkpoints: vec![7], unsigned: 0 }]);
    // A payment may be signed against the checkpoint the edge proved, at the root the whole log's entry names.
    assert_eq!(filled.checkpoint_roots.get(&7), whole.checkpoint_roots.get(&7));
}

/// A log that ends before the commands of a range that goes on from its last command takes them after its end, under
/// a pinned signer and under attested ones alike.
#[test]
fn a_range_after_the_logs_end_is_taken_after_it() {
    let entries = log();
    let through_3: Vec<LogEntry> = lacking(&entries, (4, 9), false);
    let mut whole_through_7 = replayed("gap-after-end-whole", &lacking(&entries, (8, 9), false), Vec::new()).unwrap();
    let mut filled = replayed("gap-after-end", &through_3, vec![published(&entries, 4, 7)]).unwrap();
    let dir = written("gap-after-end-attested", &through_3);
    let attested = [AccountId(EnclaveKey::test_key().address())].into();
    let fill = (SealChecks::RunEnds, vec![published(&entries, 4, 7)]);
    let ids = Identities::new();
    let mut by_attested = replay_path_with_attested_expecting(&dir, Some(DOMAIN), attested, fill, &ids).unwrap();
    for filled in [&mut filled, &mut by_attested] {
        assert_eq!(filled.engine.last_seq(), Some(7));
        assert_eq!(filled.engine.state_root(), whole_through_7.engine.state_root());
        assert_eq!(filled.gaps, [Gap { first: 4, last: 7, checkpoints: Vec::new(), unsigned: 0 }]);
    }
}

/// A gap at whose edges no checkpoint entry stood: the command after it chains from the gap's last command.
#[test]
fn a_gap_ending_between_commands_goes_on_from_its_last_commands_link() {
    let entries = log();
    let filled = replayed("gap-commands", &lacking(&entries, (4, 5), false), vec![published(&entries, 4, 5)]).unwrap();
    assert_eq!(filled.gaps, [Gap { first: 4, last: 5, checkpoints: Vec::new(), unsigned: 0 }]);
}

/// A gap whose first command followed a checkpoint entry the log lacks too: that command chains from its link.
#[test]
fn a_gap_starting_after_a_checkpoint_entry_the_log_lacks_chains_from_its_link() {
    let entries = log();
    let filled = replayed("gap-start", &lacking(&entries, (4, 5), true), vec![published(&entries, 4, 5)]).unwrap();
    assert_eq!(filled.gaps, [Gap { first: 4, last: 5, checkpoints: vec![3], unsigned: 0 }]);
}

/// A command after a gap sealed over neither the gap's last command's link nor a checkpoint's there is refused.
#[test]
fn a_command_after_a_gap_sealed_over_neither_link_is_refused() {
    let mut entries = lacking(&log(), (4, 7), false);
    let forged = EnclaveKey::test_key().seal_command(DOMAIN, B256::repeat_byte(9));
    for entry in &mut entries {
        if let LogEntry::Command(command) = entry
            && command.sequenced.seq == 8
        {
            command.seal = Some(forged.clone());
        }
    }
    let refused = replayed("gap-forged", &entries, vec![published(&log(), 4, 7)]).err().expect("refused");
    assert!(format!("{refused:#}").contains("over neither the last command's link nor a checkpoint's"), "{refused:#}");
}

/// A log that lacks commands no range holds is refused, naming the seqs.
#[test]
fn a_log_lacking_commands_no_range_holds_is_refused() {
    let entries = log();
    let refused = replayed("gap-unfilled", &lacking(&entries, (4, 7), false), vec![published(&entries, 4, 5)])
        .err()
        .expect("refused");
    assert!(format!("{refused:#}").contains("no range published on chain holds seq 6"), "{refused:#}");
}

/// A log directory that lacks a whole listed segment between two it holds, as a copy of an archive whose operator
/// withheld it: a replay reads past it only with a range to fill it from, its seals checked at run ends or each in
/// place, and refuses it without one.
#[test]
fn a_withheld_segment_is_filled_from_a_range_and_refused_without_one() {
    let entries = log();
    let mut whole = replayed("gap-segment-whole", &entries, Vec::new()).unwrap();
    let signer = Some(AccountId(EnclaveKey::test_key().address()));
    let dir = written("gap-segment", &entries);
    std::fs::remove_file(dir.join(crate::log::segment_name(4))).unwrap();
    let replay = |seals, ranges| replay_path_filling(&dir, Some(DOMAIN), signer, seals, &Identities::new(), ranges);
    let refused = replay(SealChecks::RunEnds, Vec::new()).err().expect("refused without a range");
    assert!(format!("{refused:#}").contains("a listed segment after the first on this host is missing"), "{refused:#}");
    for seals in [SealChecks::RunEnds, SealChecks::Every(crate::log::ReplayWorkers::available())] {
        let mut filled = replay(seals, vec![published(&entries, 4, 7)]).unwrap();
        assert_eq!(filled.engine.state_root(), whole.engine.state_root());
        assert_eq!(filled.gaps, [Gap { first: 4, last: 7, checkpoints: vec![7], unsigned: 0 }]);
    }
    // The check of the log against the ranges after the replay reads past the withheld segment too.
    let kept = crate::test_support::scratch_dir("gap-segment-published");
    published(&entries, 4, 7).write(&kept).unwrap();
    assert_eq!(crate::availability::published::check_log(&dir, &kept).unwrap(), 0, "the log holds none of the range");
}

/// `engine replay`'s audit, given a watcher's kept ranges (`--published`), takes from them the commands the log lacks
/// and names the gap; given none, it refuses the log.
#[test]
fn the_audit_fills_a_log_from_a_watchers_kept_ranges() {
    let entries = log();
    let dir = written("gap-audit", &lacking(&entries, (4, 7), false));
    let kept = crate::test_support::scratch_dir("gap-audit-published");
    published(&entries, 4, 7).write(&kept).unwrap();
    let audit = |published| {
        crate::replay_audit::audit(&dir, (None, published), SealChecks::RunEnds, None, (None, Some(DOMAIN)), &[])
    };
    let (audited, _) = audit(Some(kept.as_path())).expect("the audit takes the kept range");
    assert_eq!(audited.gaps, [Gap { first: 4, last: 7, checkpoints: vec![7], unsigned: 0 }]);
    assert!(audit(None).is_err(), "the log alone lacks the range's commands");
}
