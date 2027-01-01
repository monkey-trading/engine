//! What the takeover tests share: the vault's anchor at a link, a new key's recovery under the vault's records, where
//! its read ended, and edits of a log's lines and segments.

use std::collections::BTreeMap;
use std::path::Path;

use engine_core::types::AccountId;

use crate::checkpoints::{AcceptedCheckpoint, SignerHistory};
use crate::log::journal::frontier::{Anchors, OwnJournal, ReadEnd};
use crate::log::{Checkpoint, CheckpointDomain, CheckpointParent, LogEntry, ReplayWorkers};
use crate::sequencer::{ReplayedLog, Sequencer};
use crate::tee::EnclaveKey;
use crate::test_support::{log_entries, scratch_dir};

/// The vault's checkpoint at `link` as a start names it.
pub(super) fn anchors(link: &Checkpoint) -> Anchors {
    let checkpoints = vec![(link.seq, link.root.parse().unwrap())];
    Anchors { checkpoints, named: Some(link.seq), ..Anchors::default() }
}

/// The log in `dir`, holding `entries`, replayed as the start of `new`, the vault's signer in epoch 2, recovers it from
/// `parent`: the vault took `outgoing`'s checkpoints and links through `parent` in epoch 1.
pub(super) fn recovered(
    dir: &Path,
    entries: &[LogEntry],
    (new, outgoing): (&EnclaveKey, &EnclaveKey),
    parent: CheckpointParent,
    domain: CheckpointDomain,
) -> ReplayedLog {
    let old = AccountId(outgoing.address());
    let accepted = |checkpoint: &Checkpoint| AcceptedCheckpoint {
        seq: checkpoint.seq,
        root: checkpoint.root.clone(),
        signer: old,
        signer_epoch: 1,
    };
    let checkpoints = entries.iter().filter_map(|entry| match entry {
        LogEntry::Checkpoint(checkpoint) => Some(checkpoint),
        LogEntry::Link(link) => Some(&link.work.checkpoint),
        _ => None,
    });
    let checkpoints = checkpoints.filter(|checkpoint| checkpoint.seq <= parent.seq).map(accepted).collect();
    let epochs = BTreeMap::from([(1, old), (2, AccountId(new.address()))]);
    recovered_under(dir, new, parent, domain, (checkpoints, epochs)).unwrap()
}

/// The log in `dir` replayed as the start of `new`, the vault's signer, which recovers it from `parent`. The vault's
/// records are `checkpoints`, and its signers by epoch are `epochs`.
/// Error cases:
/// - the replay refuses the log
pub(super) fn recovered_under(
    dir: &Path,
    new: &EnclaveKey,
    parent: CheckpointParent,
    domain: CheckpointDomain,
    (checkpoints, epochs): (Vec<AcceptedCheckpoint>, BTreeMap<u64, AccountId>),
) -> anyhow::Result<ReplayedLog> {
    let ours = AccountId(new.address());
    let journal = OwnJournal {
        key: new.journal_mac_key(),
        domain,
        signer: ours,
        ends: Vec::new(),
        anchored: vec![(parent.seq, parent.root)],
    };
    let history = SignerHistory {
        checkpoints,
        epochs,
        own_pq: Some(new.pq_public_key().clone()),
        own_journal: Some(Box::new(journal)),
    };
    let workers = ReplayWorkers::available();
    Sequencer::read_log_with_authorities(
        dir,
        Some(domain),
        Some(ours),
        Some(parent),
        history,
        |_| {},
        None,
        None,
        None,
        workers,
    )
}

/// Where `log`'s replay ended, as a start checks it.
pub(super) fn read_end(log: &ReplayedLog) -> ReadEnd<'_> {
    let origin = &log.replayed.origin;
    ReadEnd { tail: origin.tail(), end: origin.end(), lines: log.log.lines(), broken: origin.journal_broken() }
}

/// Removes the line `line` from the log in `dir`, its listing going with it, as a host's copy that lacks it holds it.
pub(super) fn drop_line(dir: &Path, line: &str) {
    drop_lines(dir, |held| held == line);
}

/// Removes every line of the log in `dir` that `dropped` picks, its segment's listing going with it.
pub(super) fn drop_lines(dir: &Path, dropped: impl Fn(&str) -> bool) {
    for (_, path) in crate::log::list_segments(dir).unwrap() {
        let text = std::fs::read_to_string(&path).unwrap();
        let kept: String = text.lines().filter(|line| !dropped(line)).map(|line| format!("{line}\n")).collect();
        if kept != text {
            std::fs::write(&path, kept).unwrap();
            let manifest = crate::log::Manifest::load(dir).unwrap();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let listings = manifest.segments.iter().filter(|listed| listed.file != name);
            let text: String = listings.map(|listed| serde_json::to_string(&listed).unwrap() + "\n").collect();
            std::fs::write(dir.join(crate::log::MANIFEST), text).unwrap();
        }
    }
}

/// Edits the lines of the log in `dir`'s segments with `edit`, which changes a segment's lines where it returns `Some`.
/// A segment it changes loses its listing, as `drop_lines` leaves it.
pub(super) fn edit_lines(dir: &Path, edit: impl Fn(&mut Vec<String>) -> Option<()>) {
    let segments = crate::log::list_segments(dir).unwrap();
    for (_, path) in segments.iter().rev() {
        let text = std::fs::read_to_string(path).unwrap();
        let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
        if edit(&mut lines).is_some() {
            std::fs::write(path, lines.join("\n") + "\n").unwrap();
            let manifest = crate::log::Manifest::load(dir).unwrap();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let listings = manifest.segments.iter().filter(|listed| listed.file != name);
            let text: String = listings.map(|listed| serde_json::to_string(&listed).unwrap() + "\n").collect();
            std::fs::write(dir.join(crate::log::MANIFEST), text).unwrap();
            return;
        }
    }
}

/// A copy of the log in `dir` in segments of four commands, so a start's window of its newest segments leaves out the
/// log's start and walks from the first place to start in it.
pub(super) fn windowed(dir: &Path, label: &str) -> std::path::PathBuf {
    let copy = scratch_dir(label);
    std::fs::create_dir_all(&copy).unwrap();
    let log = crate::log::SegmentedLog::open(&copy, |_| Ok(())).unwrap();
    let mut writer = log.into_writer(4, tokio::sync::watch::channel(Default::default()).0).unwrap();
    for entry in log_entries(dir) {
        writer.append(&entry).unwrap();
    }
    writer.flush().unwrap();
    let segments = crate::log::list_segments(&copy).unwrap().len();
    assert!(segments > crate::log::journal::frontier::SEGMENTS, "{segments} segments, more than a window's");
    copy
}
