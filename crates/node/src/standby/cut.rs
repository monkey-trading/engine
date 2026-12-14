//! A copy cut back to one of its checkpoints: a takeover's, to the checkpoint it resumes from, and a
//! replica's, to the last checkpoint before a tail no accepted signer sealed; and a promotion's, to its
//! predecessor's last `pq` seal (`cut_to_seal`). Each cut runs behind a
//! `takeover.json` marker, from which everything that reads or extends a copy first finishes a cut a crash
//! interrupted (`finish`): an open of the copy (`open_copy_replayed`), a whole-log take
//! (`handover::successor::take_with`), the archive restore before one (`handover::sync_predecessor_log`)
//! and a takeover's start (`node::keys::cut_to_finalized_anchor`). The truncation lists the copy's end
//! state before it removes any file.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::Context;

use engine_core::types::AccountId;
use tracing::warn;

use crate::checkpoints::Takeover;
use crate::log::{LogEntry, MANIFEST, segment_seq, truncate_to_checkpoint};

/// Truncates the copy in `dir` after the checkpoint `to` names, behind the marker.
/// Error cases:
/// - the marker cannot be written, synced or removed, or the truncation fails
pub(crate) fn cut_marked(dir: &Path, to: &Takeover) -> anyhow::Result<()> {
    // Published whole, or not at all: a marker a crash cut short would block every open.
    let staged = dir.join("takeover.json.staging");
    std::fs::write(&staged, serde_json::to_string(to).context("encoding the takeover marker")?)
        .context("writing the takeover marker")?;
    std::fs::File::open(&staged)?.sync_all().context("syncing the takeover marker")?;
    std::fs::rename(&staged, dir.join("takeover.json")).context("publishing the takeover marker")?;
    // The marker is listed before the truncation replaces the manifest.
    sync(dir)?;
    truncate_to_checkpoint(dir, to.seq, &to.root)?;
    unmark(dir)
}

/// Truncates the copy in `dir` before its first command after the one at `seq`, the last its predecessor's `pq` seal
/// names with no command between them, behind a marker of its own: a promotion goes on from there, so every run end in
/// the log stays sealed.
/// Error cases:
/// - the marker cannot be written, synced or removed, or the truncation fails
pub(crate) fn cut_to_seal(dir: &Path, seq: u64) -> anyhow::Result<()> {
    let staged = dir.join("sealed-cut.json.staging");
    std::fs::write(&staged, seq.to_string()).context("writing the sealed cut marker")?;
    std::fs::File::open(&staged)?.sync_all().context("syncing the sealed cut marker")?;
    std::fs::rename(&staged, dir.join("sealed-cut.json")).context("publishing the sealed cut marker")?;
    sync(dir)?;
    crate::log::truncate::truncate_after_command(dir, seq)?;
    std::fs::remove_file(dir.join("sealed-cut.json")).context("removing the sealed cut marker")?;
    sync(dir)
}

/// The command a copy goes on from when the operator in effect's log refuses its tail while another signer than
/// `followed`, the operator in effect, sealed the copy's last command, as after a promotion: the last command that
/// signer's `pq` seal follows with no command between, when commands follow it, the copy's newest segments read back
/// until one holds such a seal, however small its segments. A promotion went on from that seal or one before it, so
/// the commands past it are provisional; `None` otherwise, and at once, from the newest segment alone, when `followed`
/// sealed the copy's last command. With the command, the signer whose tail it is.
/// Error cases:
/// - a segment cannot be read, or holds a line that is no entry
pub(crate) fn provisional_from(dir: &Path, followed: AccountId) -> anyhow::Result<Provisional> {
    let files = crate::log::list_segments(dir)?;
    let mut window = 1;
    let (last, clean) = loop {
        let first = files.len().saturating_sub(window);
        let (last, clean) = last_clean(&files[first..])?;
        // The operator in effect's own tail is never provisional, whatever the copy holds before it.
        if last.is_some_and(|(_, sealer)| sealer == Some(followed)) {
            return Ok(None);
        }
        if clean.is_some() || first == 0 {
            break (last, clean);
        }
        window = window.saturating_mul(2);
    };
    let (Some((tip, Some(sealer))), Some((seq, by))) = (last, clean) else { return Ok(None) };
    Ok((sealer != followed && by == sealer && seq < tip).then_some((seq, sealer)))
}

/// A copy's end: its newest segment and that segment's length; `None` for a copy with no segment.
type CopyEnd = Option<(PathBuf, u64)>;

/// A provisional tail's last clean command and its signer (`provisional_from`).
type Provisional = Option<(u64, AccountId)>;

/// What a follower's last read of its copy for a provisional tail found (`provisional_from`): the copy's end it read,
/// the operator in effect it read for, and the command it found with its tail's signer. A retry on a copy whose end
/// has not moved, for the same operator, reads nothing again. Each follower keeps its own.
#[derive(Default)]
pub(crate) struct ProvisionalScan(Option<(CopyEnd, AccountId, Provisional)>);

impl ProvisionalScan {
    /// `provisional_from` for the copy in `dir` and `followed`, or what the last read found while the copy's end and
    /// `followed` are the same; a copy that cannot be read is taken as holding no provisional tail, under a warning:
    /// its caller then pages the rollback and keeps the copy as it is. The read is of the host's disk, so a seal it
    /// finds below `verified`, the last clean seal the follower took from its operator and holds in memory, is no
    /// cut either: the host took seals out of the copy, and the rollback pages. Nor is a tail one of `own` sealed, the
    /// keys this node held as the operator: a replaced operator's acknowledged commands, which its caller sets aside
    /// and records.
    pub(crate) fn of(
        &mut self,
        dir: &Path,
        followed: AccountId,
        (verified, own): (Option<u64>, &BTreeSet<AccountId>),
    ) -> Option<u64> {
        let read = copy_end(dir).and_then(|end| match &self.0 {
            Some((read, by, found)) if (read, by) == (&end, &followed) => Ok(*found),
            _ => {
                let found = provisional_from(dir, followed)?;
                self.0 = Some((end, followed, found));
                Ok(found)
            }
        });
        let found = read.inspect_err(|e| warn!("reading the copy for a provisional tail failed: {e:#}")).ok().flatten();
        let (seq, sealer) = found?;
        if let Some(verified) = verified.filter(|verified| seq < *verified) {
            warn!(seq, verified, "the copy's last clean seal on disk is below the one its follower took: not cut");
            return None;
        }
        (!own.contains(&sealer)).then_some(seq)
    }
}

/// The end of the copy in `dir` (`CopyEnd`).
/// Error cases:
/// - the copy cannot be listed, or its newest segment's length read
fn copy_end(dir: &Path) -> anyhow::Result<CopyEnd> {
    let Some((_, newest)) = crate::log::list_segments(dir)?.pop() else { return Ok(None) };
    let length = std::fs::metadata(&newest).with_context(|| format!("{}", newest.display()))?.len();
    Ok(Some((newest, length)))
}

/// The last command of some segments and its sealer, and the last seal in them that follows its command with no
/// command between, with its signer.
type LastClean = (Option<(u64, Option<AccountId>)>, Option<(u64, AccountId)>);

/// The `LastClean` of `files`.
/// Error cases:
/// - a segment cannot be read, or holds a line that is no entry
fn last_clean(files: &[(u64, PathBuf)]) -> anyhow::Result<LastClean> {
    let mut last: Option<(u64, Option<AccountId>)> = None;
    let mut clean: Option<(u64, AccountId)> = None;
    for (_, path) in files {
        let input = std::io::BufReader::new(std::fs::File::open(path).with_context(|| format!("{}", path.display()))?);
        crate::log::read_lines(input, |n, line| {
            match crate::log::parse_line(n, line).ok().flatten().filter(|_| line.ends_with(b"\n")) {
                Some(LogEntry::Command(command)) => {
                    last = Some((command.sequenced.seq, command.seal.map(|seal| seal.signer)));
                }
                Some(LogEntry::Pq(seal)) if last == Some((seal.seq, Some(seal.signer))) => {
                    clean = Some((seal.seq, seal.signer));
                }
                _ => {}
            }
            Ok(())
        })?;
    }
    Ok((last, clean))
}

/// Cuts the copy in `dir` back to the command at `seq` (`ProvisionalScan`), whose tail the operator in effect's log
/// refused, and opens it again for `followed`, whose stream it then follows on from there.
/// Error cases:
/// - the cut or the open fails
pub(super) fn reopen_at_seal(
    dir: &Path,
    seq: u64,
    segment_commands: u64,
    followed: super::Chain,
) -> anyhow::Result<(crate::log::LogWriter, super::Chain)> {
    tracing::warn!(seq, "the copy's tail past its last signer's last seal is provisional: it goes on from that seal");
    cut_to_seal(dir, seq)?;
    super::open_copy(dir, segment_commands, followed)
}

/// Finishes a cut the marker in `dir` names, if one is there: whether or not what the crash left opens,
/// since a cut interrupted after it removed the later segments, before it trimmed its checkpoint's,
/// leaves a copy that opens holding part of what it cut.
/// Error cases:
/// - the marker is there but cannot be read, parsed or removed, or the truncation fails
pub(crate) fn finish(dir: &Path) -> anyhow::Result<()> {
    match std::fs::read_to_string(dir.join("sealed-cut.json")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        read => {
            let seq = read.context("reading the interrupted sealed cut marker")?;
            let seq = seq.trim().parse().context("parsing the interrupted sealed cut marker")?;
            cut_to_seal(dir, seq).context("repairing the interrupted sealed cut")?;
        }
    }
    let bytes = match std::fs::read(dir.join("takeover.json")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        read => read.context("reading the interrupted takeover marker")?,
    };
    let to: Takeover = serde_json::from_slice(&bytes).context("parsing the interrupted takeover marker")?;
    truncate_to_checkpoint(dir, to.seq, &to.root).context("repairing the interrupted takeover")?;
    unmark(dir)
}

/// Removes the marker from `dir` for good, before the copy can grow past its checkpoint: a marker a power
/// loss brought back would cut the copy again.
/// Error cases:
/// - the marker cannot be removed, or the directory synced
fn unmark(dir: &Path) -> anyhow::Result<()> {
    std::fs::remove_file(dir.join("takeover.json")).context("removing the takeover marker")?;
    sync(dir)
}

/// Copies the copy's segment files in `dir` that may hold seq `from` or a later one, with its manifest,
/// to `<dir>.unaccepted-<from>`, over what an earlier open left there: what a cut back from `from`
/// drops, kept as evidence. Returns where they went.
/// Error cases:
/// - the copy cannot be listed, or a file cannot be copied or synced
pub(super) fn keep_tail(dir: &Path, from: u64) -> anyhow::Result<PathBuf> {
    let mut aside = dir.as_os_str().to_owned();
    aside.push(format!(".unaccepted-{from}"));
    let aside = PathBuf::from(aside);
    if aside.exists() {
        std::fs::remove_dir_all(&aside).with_context(|| format!("removing {}", aside.display()))?;
    }
    std::fs::create_dir_all(&aside).with_context(|| format!("creating {}", aside.display()))?;
    let mut segments = Vec::new();
    for file in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let file = file?;
        if let Some(first) = segment_seq(&file.file_name().to_string_lossy()) {
            segments.push((first, file.file_name()));
        }
    }
    segments.sort();
    let start = segments.iter().rposition(|(first, _)| *first <= from).unwrap_or(0);
    let manifest = dir.join(MANIFEST).exists().then_some(std::ffi::OsString::from(MANIFEST));
    for name in segments.split_off(start).into_iter().map(|(_, name)| name).chain(manifest) {
        let to = aside.join(&name);
        std::fs::copy(dir.join(&name), &to).with_context(|| format!("copying {}", to.display()))?;
        std::fs::File::open(&to)?.sync_all().with_context(|| format!("syncing {}", to.display()))?;
    }
    sync(&aside)?;
    // The evidence is listed beside the copy before the cut it precedes removes anything.
    sync(aside.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new(".")))?;
    Ok(aside)
}

/// Forces the directory's entries to storage.
/// Error cases:
/// - the directory cannot be opened or synced
fn sync(dir: &Path) -> anyhow::Result<()> {
    std::fs::File::open(dir)?.sync_all().with_context(|| format!("syncing {}", dir.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A marker that is there but cannot be read stops the open rather than reading as none, which would
    /// let the copy grow under a cut that a later read would finish.
    #[test]
    fn a_marker_that_cannot_be_read_is_not_taken_for_none() {
        let dir = crate::test_support::scratch_dir("cut-unreadable-marker");
        std::fs::create_dir_all(dir.join("takeover.json")).unwrap();
        let refused = finish(&dir).expect_err("an unreadable marker read as none");
        assert!(format!("{refused:#}").contains("reading the interrupted takeover marker"), "{refused:#}");
        assert!(finish(&crate::test_support::scratch_dir("cut-no-marker")).is_ok(), "no marker refused the open");
    }

    /// A promotion's cut back to a seal keeps every entry at its seq, the seal among them, drops the first command
    /// after it and everything later, leaves a log that opens, and finishes from its marker after a crash.
    #[tokio::test]
    async fn a_cut_to_a_seal_keeps_the_seals_seq_and_drops_the_rest() {
        use crate::log::LogEntry;
        use crate::test_support::log_entries;
        let dir = crate::test_support::scratch_dir("cut-to-seal");
        sealed_ticks(&dir, 6).await;
        let entries = log_entries(&dir);
        // A seal no command separates from its command, with commands after it.
        let mut last = None;
        let mut clean = Vec::new();
        for entry in &entries {
            match entry {
                LogEntry::Command(command) => last = Some(command.sequenced.seq),
                LogEntry::Pq(seal) if Some(seal.seq) == last => clean.push(seal.seq),
                _ => {}
            }
        }
        let to = *clean.iter().rev().nth(1).expect("two clean seals");
        assert!(to < last.unwrap(), "commands follow the seal");
        std::fs::write(dir.join("sealed-cut.json"), to.to_string()).unwrap();
        finish(&dir).unwrap();
        assert!(!dir.join("sealed-cut.json").exists(), "the marker is removed once the cut is done");
        let cut = log_entries(&dir);
        let kept: Vec<_> = entries.iter().take(cut.len()).collect();
        assert_eq!(cut.iter().collect::<Vec<_>>(), kept, "the cut keeps the log before it as it was");
        let commands = cut.iter().filter_map(|entry| match entry {
            LogEntry::Command(command) => Some(command.sequenced.seq),
            _ => None,
        });
        assert_eq!(commands.max(), Some(to), "the cut drops every command after the seal's");
        assert!(cut.iter().any(|entry| matches!(entry, LogEntry::Pq(seal) if seal.seq == to)), "the seal stays");
        let next = &entries[cut.len()];
        assert!(matches!(next, LogEntry::Command(command) if command.sequenced.seq == to + 1), "{next:?}");
        cut_to_seal(&dir, to).unwrap();
        assert_eq!(log_entries(&dir), cut, "a second cut changes nothing");
        crate::log::SegmentedLog::open(&dir, |_| Ok(())).expect("the cut log opens");
    }

    /// A provisional tail over more segments than the newest three, as a copy of a command a segment holds, is read
    /// back to its signer's clean seal.
    #[tokio::test]
    async fn a_provisional_tail_over_many_segments_is_read_back_to_its_seal() {
        use crate::log::LogEntry;
        use crate::test_support::log_entries;
        let dir = crate::test_support::scratch_dir("cut-provisional-many");
        sealed_ticks(&dir, 2).await;
        let clean = log_entries(&dir).iter().rev().find_map(|entry| match entry {
            LogEntry::Command(command) => Some(command.sequenced.seq),
            _ => None,
        });
        for _ in 0..5 {
            crate::test_support::forge_command(&dir);
        }
        // The same entries, a segment a command.
        let split = crate::test_support::scratch_dir("cut-provisional-many-split");
        std::fs::create_dir_all(&split).unwrap();
        let mut segment: Option<(u64, String)> = None;
        for entry in log_entries(&dir) {
            if let LogEntry::Command(command) = &entry {
                if let Some((first, lines)) = segment.take() {
                    std::fs::write(split.join(crate::log::segment_name(first)), lines).unwrap();
                }
                segment = Some((command.sequenced.seq, String::new()));
            }
            let (_, lines) = segment.as_mut().expect("the log starts with a command");
            lines.push_str(&(serde_json::to_string(&entry).unwrap() + "\n"));
        }
        let (first, lines) = segment.unwrap();
        std::fs::write(split.join(crate::log::segment_name(first)), lines).unwrap();
        let found = provisional_from(&split, AccountId([9; 20])).unwrap().map(|(seq, _)| seq);
        assert_eq!(found, clean, "the seal five segments back");
    }

    /// The operator in effect's own tip is read from the copy's newest segment alone: no earlier segment is read, as
    /// one that cannot be read shows, however far back a read for another signer's seal would go.
    #[tokio::test]
    async fn the_operator_in_effects_own_tip_is_read_from_the_newest_segment_alone() {
        let dir = crate::test_support::scratch_dir("cut-provisional-own-tip");
        sealed_ticks(&dir, 4).await;
        // No seal is left for a read back to stop at.
        crate::test_support::strip_seals(&dir);
        let segments = crate::log::list_segments(&dir).unwrap();
        assert!(segments.len() > 1, "the copy holds earlier segments");
        // Each earlier segment is a directory in place of its file, which no read gets through.
        for (_, path) in &segments[..segments.len() - 1] {
            std::fs::remove_file(path).unwrap();
            std::fs::create_dir(path).unwrap();
        }
        let sealer = AccountId(crate::tee::EnclaveKey::test_key().address());
        assert_eq!(provisional_from(&dir, sealer).unwrap(), None, "the operator in effect's own tip");
        assert!(provisional_from(&dir, AccountId([9; 20])).is_err(), "another signer's tip reads back");
    }

    /// What a read for a provisional tail found is kept by the copy's end and the operator in effect: a retry on the
    /// copy unchanged reads nothing again, while another operator, or a copy whose end moved, is read afresh.
    #[tokio::test]
    async fn a_scan_of_an_unchanged_copy_is_not_read_again() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = crate::test_support::scratch_dir("cut-provisional-scan");
        sealed_ticks(&dir, 4).await;
        let clean = crate::test_support::log_entries(&dir).iter().rev().find_map(|entry| match entry {
            LogEntry::Command(command) => Some(command.sequenced.seq),
            _ => None,
        });
        crate::test_support::forge_command(&dir);
        let other = AccountId([9; 20]);
        let mut scan = ProvisionalScan::default();
        let of = |scan: &mut ProvisionalScan, by| scan.of(&dir, by, (None, &BTreeSet::new()));
        assert_eq!(of(&mut scan, other), clean, "another signer's tail past its seal");
        // From here on no segment can be read, but each can be listed and its length read.
        let readable = |mode| {
            for (_, path) in crate::log::list_segments(&dir).unwrap() {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
            }
        };
        readable(0o000);
        assert_eq!(of(&mut scan, other), clean, "kept for the copy's end");
        assert_eq!(of(&mut ProvisionalScan::default(), other), None, "a fresh read fails");
        assert_eq!(of(&mut scan, AccountId([8; 20])), None, "another operator's is read afresh");
        readable(0o644);
        crate::test_support::forge_command(&dir);
        readable(0o000);
        assert_eq!(of(&mut scan, other), None, "a copy whose end moved is read afresh");
        readable(0o644);
    }

    /// A provisional cut stands no lower than the last clean seal the follower took from its operator: a host that took
    /// the copy's seals after an earlier one out of its disk, so a read finds the earlier one, cuts nothing below the
    /// seal the live replica verified, or the standby's chain took, and the rollback pages; and a tail this node's own
    /// keys sealed, a replaced operator's acknowledged commands, is never cut.
    #[tokio::test]
    async fn a_cut_holds_to_the_seal_its_follower_took_and_never_to_this_nodes_own_tail() {
        use crate::log::LogEntry;
        let dir = crate::test_support::scratch_dir("cut-provisional-verified");
        sealed_ticks(&dir, 6).await;
        crate::test_support::forge_command(&dir);
        let (sealer, other) = (AccountId(crate::tee::EnclaveKey::test_key().address()), AccountId([9; 20]));
        let domain = crate::log::CheckpointDomain { chain_id: 31_337, vault: AccountId([0; 20]) };
        // What the follower took before the host's change: the replica's verified clean seal, and the standby's chain.
        let replica = super::super::Follower::open(&dir, 1024, domain, sealer, [sealer].into(), None, |_| {}).unwrap();
        let verified = replica.replica().clean().map(|clean| clean.seq);
        drop(replica);
        let (_writer, chain) = super::super::open_copy(&dir, 1024, super::super::Chain::new(domain, sealer)).unwrap();
        assert_eq!(chain.clean(), verified, "the chain took the replica's clean seal");
        let none = BTreeSet::new();
        assert_eq!(ProvisionalScan::default().of(&dir, other, (verified, &none)), verified, "the honest cut");
        // The host takes the last seal out of the copy's disk.
        let newest = crate::log::list_segments(&dir).unwrap().pop().unwrap().1;
        let bytes = std::fs::read(&newest).unwrap();
        let lines: Vec<&[u8]> = bytes.split_inclusive(|byte| *byte == b'\n').collect();
        let last_seal = lines.iter().rposition(|line| matches!(serde_json::from_slice(line), Ok(LogEntry::Pq(_))));
        let kept: Vec<&[u8]> =
            lines.iter().enumerate().filter(|(at, _)| Some(*at) != last_seal).map(|(_, l)| *l).collect();
        std::fs::write(&newest, kept.concat()).unwrap();
        let stripped = ProvisionalScan::default().of(&dir, other, (None, &none));
        assert!(stripped.is_some_and(|seq| Some(seq) < verified), "the disk now shows an earlier seal: {stripped:?}");
        assert_eq!(ProvisionalScan::default().of(&dir, other, (verified, &none)), None, "the replica's seal holds");
        assert_eq!(ProvisionalScan::default().of(&dir, other, (chain.clean(), &none)), None, "the chain's seal holds");
        // A tail this node's own keys sealed.
        let own = [sealer].into();
        assert_eq!(ProvisionalScan::default().of(&dir, other, (None, &own)), None, "this node's own tail");
    }

    /// A copy whose signer seals every batch, `ticks` ticks after its genesis.
    async fn sealed_ticks(dir: &Path, ticks: usize) {
        let node = crate::test_support::TestSequencer::start_sealing_every_batch(dir, 1024);
        for _ in 0..ticks {
            node.submit(engine_core::command::Command::Tick).await;
        }
        node.stop().await;
    }

    /// A tail is provisional only past the last clean seal of a signer other than the operator in effect: the
    /// operator's own tail past its seal is evidence of a rollback, never cut, and a tip its seal follows cuts
    /// nothing; and a standby that cuts a provisional tail opens the copy again at the seal.
    #[tokio::test]
    async fn only_another_signers_tail_past_its_clean_seal_is_provisional() {
        use crate::log::LogEntry;
        use crate::test_support::log_entries;
        let dir = crate::test_support::scratch_dir("cut-provisional-from");
        sealed_ticks(&dir, 4).await;
        let (sealer, other) = (AccountId(crate::tee::EnclaveKey::test_key().address()), AccountId([9; 20]));
        assert_eq!(provisional_from(&dir, other).unwrap(), None, "a tip its seal follows is not provisional");
        let clean = log_entries(&dir).iter().rev().find_map(|entry| match entry {
            LogEntry::Command(command) => Some(command.sequenced.seq),
            _ => None,
        });
        crate::test_support::forge_command(&dir);
        assert_eq!(provisional_from(&dir, sealer).unwrap(), None, "the operator in effect's own tail was cut");
        let found = provisional_from(&dir, other).unwrap();
        assert_eq!(found, clean.map(|seq| (seq, sealer)), "another signer's tail past its seal stood, with its signer");
        let domain = crate::log::CheckpointDomain { chain_id: 31_337, vault: AccountId([0; 20]) };
        let (_writer, _chain) =
            reopen_at_seal(&dir, clean.unwrap(), 1024, super::super::Chain::new(domain, other)).unwrap();
        let last = log_entries(&dir).iter().rev().find_map(|entry| match entry {
            LogEntry::Command(command) => Some(command.sequenced.seq),
            _ => None,
        });
        assert_eq!(last, clean, "the reopened copy goes on from the seal");
    }
}
