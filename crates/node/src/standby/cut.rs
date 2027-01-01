//! A copy cut back to one of its checkpoints. A takeover cuts its copy to the checkpoint it resumes from, which may be
//! a rebuilt link the copy holds after later commands. A replica cuts its copy to the last checkpoint before a tail no
//! accepted signer sealed. A promotion cuts its copy to its predecessor's last `pq` seal (`cut_to_seal`). Each cut runs
//! behind a `takeover.json` marker, from which everything that reads or extends a copy first finishes a cut a crash
//! interrupted (`finish`): an open of the copy (`open_copy_replayed`), a whole-log take
//! (`handover::successor::take_with`), the archive restore before one (`handover::sync_predecessor_log`) and a
//! takeover's start (`node::keys::cut_to_finalized_anchor`). The truncation lists the copy's end state before it
//! removes any file.

use std::path::{Path, PathBuf};

use anyhow::Context;

use engine_core::types::AccountId;
use tracing::warn;

use crate::checkpoints::Takeover;
use crate::log::{LogEntry, MANIFEST, segment_seq, truncate_to_checkpoint};

/// Truncates the copy in `dir` after the checkpoint `to` names, behind the marker. The copy may hold that checkpoint as
/// a rebuilt link, as when the outgoing operator failed after the vault took a link and before it took the checkpoint
/// over it. The copy then ends after the entries at the link's seq, with the links the cut keeps after them and that
/// link last (`log::truncate::truncate_to_link`). The marker carries the links, so a cut a crash interrupts is finished
/// from it.
/// Error cases:
/// - the copy cannot be read for a link at `to`'s seq and root
/// - the marker cannot be written, synced or removed, or the truncation fails
pub(crate) fn cut_marked(dir: &Path, to: &Takeover) -> anyhow::Result<()> {
    let links = crate::log::truncate::link_lines(dir, to.seq, &to.root)?.unwrap_or_default();
    tracing::info!(
        seq = to.seq,
        root = %to.root,
        links = links.len(),
        "cutting the copy back to the vault's checkpoint and the rebuilt links it keeps"
    );
    let marker = Marker { seq: to.seq, root: to.root.clone(), signer: to.signer, links };
    // Published whole, or not at all: a marker a crash cut short would block every open.
    let staged = dir.join("takeover.json.staging");
    std::fs::write(&staged, serde_json::to_string(&marker).context("encoding the takeover marker")?)
        .context("writing the takeover marker")?;
    std::fs::File::open(&staged)?.sync_all().context("syncing the takeover marker")?;
    std::fs::rename(&staged, dir.join("takeover.json")).context("publishing the takeover marker")?;
    // The marker is listed before the truncation replaces the manifest.
    sync(dir)?;
    marker.truncate(dir)?;
    unmark(dir)
}

/// What a takeover's cut writes in its `takeover.json` marker: the checkpoint it cuts back to (`Takeover`), and the
/// lines of the rebuilt links it keeps, where the copy holds that checkpoint as a link (`log::truncate::link_lines`).
/// A marker with no links has a `Takeover`'s fields alone, as releases before links wrote it.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    seq: u64,
    root: String,
    signer: AccountId,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    links: Vec<String>,
}

impl Marker {
    /// Truncates the copy in `dir` to the marker's checkpoint, or to its link's command and the links it keeps.
    /// Error cases:
    /// - the truncation fails
    fn truncate(&self, dir: &Path) -> anyhow::Result<()> {
        match self.links.is_empty() {
            true => truncate_to_checkpoint(dir, self.seq, &self.root),
            false => crate::log::truncate::truncate_to_link(dir, self.seq, &self.links),
        }
    }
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

/// What a follower's last read of its copy for a provisional tail found (`provisional_from`), and whether that tail is
/// this node's own, once asked. A retry on a copy whose end has not moved, for the same operator, reads and asks
/// nothing again. Each follower keeps its own.
#[derive(Default)]
pub(crate) struct ProvisionalScan(Option<Scanned>);

/// One read of a copy for a provisional tail (`ProvisionalScan`).
struct Scanned {
    /// The copy's end it read.
    end: CopyEnd,
    /// The operator in effect it read for.
    followed: AccountId,
    /// The command it found, with its tail's signer.
    found: Provisional,
    /// Whether that tail is this node's own writes as the operator, once a cut asked.
    own: Option<bool>,
}

impl ProvisionalScan {
    /// The command the copy in `dir` is cut back to when `followed`'s log refuses its tail: the one `provisional_from`
    /// finds, read again only once the copy's end or `followed` moves. A copy that cannot be read is taken as holding
    /// no provisional tail, under a warning: its caller then pages the rollback and keeps the copy as it is. The read
    /// is of the host's disk, so a seal it finds below `verified`, the last clean seal the follower took from its
    /// operator and holds in memory, is no cut either: the host took seals out of the copy, and the rollback pages.
    /// Nor is a tail `own` says is this node's own writes as the operator: a replaced operator's acknowledged
    /// commands, which its caller sets aside and records. `own` is asked only once a tail is found, once per read.
    pub(crate) fn cut(
        &mut self,
        dir: &Path,
        followed: AccountId,
        verified: Option<u64>,
        own: impl FnOnce() -> bool,
    ) -> Option<u64> {
        let read = copy_end(dir).and_then(|end| {
            if !self.0.as_ref().is_some_and(|scanned| (&scanned.end, scanned.followed) == (&end, followed)) {
                let found = provisional_from(dir, followed)?;
                self.0 = Some(Scanned { end, followed, found, own: None });
            }
            Ok(())
        });
        if let Err(e) = read {
            warn!("reading the copy for a provisional tail failed: {e:#}");
            return None;
        }
        let scanned = self.0.as_mut()?;
        let (seq, _) = scanned.found?;
        if let Some(verified) = verified.filter(|verified| seq < *verified) {
            warn!(seq, verified, "the copy's last clean seal on disk is below the one its follower took: not cut");
            return None;
        }
        (!*scanned.own.get_or_insert_with(own)).then_some(seq)
    }
}

/// The command a standby's copy is cut back to when the operator in effect's log refuses its tail (`ProvisionalScan`),
/// held to the last clean seal its chain `copied` took. A standby holds no operator keys, so no tail is its own.
pub(super) fn standby_cut(
    provisional: &mut ProvisionalScan,
    dir: &Path,
    followed: AccountId,
    copied: &super::Chain,
) -> Option<u64> {
    provisional.cut(dir, followed, copied.clean(), || false)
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
    let marker: Marker = serde_json::from_slice(&bytes).context("parsing the interrupted takeover marker")?;
    marker.truncate(dir).context("repairing the interrupted takeover")?;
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
pub(super) fn sync(dir: &Path) -> anyhow::Result<()> {
    std::fs::File::open(dir)?.sync_all().with_context(|| format!("syncing {}", dir.display()))
}

mod record;
pub(crate) use record::{Standing, clear_rollback, keep_rollback, kept_rollback, rollback_standing};
#[cfg(test)]
pub(crate) use record::{cut_rollback, mark_rollback, pending_rollback};
pub(crate) use record::{keep_seal_rollback, named_rollback, unnamed};

#[cfg(test)]
mod tests;
