//! Takeover truncation of a standby's log copy: dropping everything after the checkpoint a
//! promotion resumes from, which the outgoing operator published but the vault never accepted, and
//! the read of the log's last checkpoint a start decides that cut by. A cut to a rebuilt link ends
//! the copy after the entries at the link's seq. It writes back after them the chain of links the
//! vault took on the way to that link (`link_lines`, `truncate_to_link`).
//!
//! The surgery is ordered so any crash leaves a state `SegmentedLog::open` accepts and the next
//! start can resume: the manifest is rewritten first (dropping the listings that would reference
//! a trimmed or deleted file), then later segments are deleted newest first, then the target
//! segment is trimmed. A crash before the trim leaves the segment unlisted with its tail intact,
//! which the next start truncates again; a crash between deletions leaves the newest remaining
//! file unlisted and last, which opens as the open segment.

use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use alloy::primitives::B256;
use anyhow::{Context, bail, ensure};

use crate::log::segments::{Segment, list_segments, segment_name, segment_seq};
use crate::log::{Checkpoint, LogEntry, MANIFEST, SegmentInfo, parse_line};

/// The manifest's last bytes read first to find its newest listings, a few hundred of them; each later
/// read takes four times as many.
const MANIFEST_TAIL_BYTES: u64 = 64 * 1024;

/// The last checkpoint the log in `dir` holds, read from its newest segment back to the first that
/// holds one, so a start's takeover cut reads about one checkpoint interval of the log, however long
/// it is. The segments are found from the manifest's end: the newest listings, and before them the
/// segment after the newest, which the writer has not listed yet, when it is there. No segment may
/// follow the one the writer appends to, as a whole read requires; the directory's names alone show
/// that. A listed segment matches its listing before any of it is read, as a whole read checks it,
/// and the unlisted one's torn last line is left out, as a whole read leaves it out. `None` when no
/// segment holds a checkpoint.
/// Error cases:
/// - the manifest or a segment cannot be read, a manifest line is not a listing, a segment follows the
///   one the writer appends to, or a segment read differs from its listing, holds an invalid entry or
///   does not start with its command
pub(crate) fn last_checkpoint(dir: &Path) -> anyhow::Result<Option<Checkpoint>> {
    let mut window = MANIFEST_TAIL_BYTES;
    let (mut listings, mut whole) = manifest_tail(dir, window)?;
    while listings.is_empty() && !whole {
        window = window.saturating_mul(4);
        (listings, whole) = manifest_tail(dir, window)?;
    }
    let next = match listings.first() {
        Some(listed) => listed.last_seq.checked_add(1).context("the newest listing's last seq overflows")?,
        None => 0,
    };
    let open = dir.join(segment_name(next));
    let open_exists = open.try_exists().with_context(|| format!("probing {}", open.display()))?;
    let appended = if open_exists { Some(next) } else { listings.first().map(|listed| listed.first_seq) };
    let newest = newest_segment(dir)?;
    ensure!(
        newest == appended,
        "segment {newest:?} in {} follows the one the writer appends to, {appended:?}",
        dir.display()
    );
    if open_exists && let Some(checkpoint) = last_in(next, &open, None)? {
        return Ok(Some(checkpoint));
    }
    let mut below = next;
    loop {
        let unread = below;
        for listed in listings.iter().filter(|listed| listed.first_seq < unread) {
            if let Some(checkpoint) =
                last_in(listed.first_seq, &dir.join(segment_name(listed.first_seq)), Some(listed))?
            {
                return Ok(Some(checkpoint));
            }
            below = listed.first_seq;
        }
        if whole {
            return Ok(None);
        }
        window = window.saturating_mul(4);
        (listings, whole) = manifest_tail(dir, window)?;
    }
}

/// The seq the newest segment file in `dir` is named for, from the directory's names alone; `None` for
/// a directory with none, or none at all.
/// Error cases:
/// - the directory exists but cannot be listed
fn newest_segment(dir: &Path) -> anyhow::Result<Option<u64>> {
    let listing = match fs::read_dir(dir) {
        Ok(listing) => listing,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("listing {}", dir.display())),
    };
    let mut newest = None;
    for item in listing {
        let name = item.with_context(|| format!("listing {}", dir.display()))?.file_name();
        newest = newest.max(name.to_str().and_then(segment_seq));
    }
    Ok(newest)
}

/// The last checkpoint in the segment named for `first_seq` at `path`, read as `SegmentedLog::open`
/// reads it: one `listed` matches its listing before any of it is read, and an unlisted one's torn
/// last line is left out.
/// Error cases:
/// - the segment cannot be read, differs from its listing, holds an invalid entry, or does not start
///   with the command for `first_seq`
fn last_in(first_seq: u64, path: &Path, listed: Option<&SegmentInfo>) -> anyhow::Result<Option<Checkpoint>> {
    let unread = &mut crate::log::journal::lines::Lines::default();
    let segment = Segment::read(first_seq, path, listed, (&mut None, unread), &mut |_| Ok(()))
        .with_context(|| format!("segment {}", path.display()))?;
    if let Some(listed) = listed {
        ensure!(
            segment.info() == *listed,
            "{} does not match {MANIFEST}: on disk {:?}, listed {listed:?}",
            path.display(),
            segment.info()
        );
    }
    Ok(segment.checkpoints.last().map(|locator| locator.checkpoint.clone()))
}

/// The listings in the last `window` bytes of the manifest in `dir`, newest first, and whether those
/// bytes are the whole manifest. A line the window cuts into is left out, and so is a last line with
/// no line break, which a crash while listing leaves, as `Manifest::read` leaves it out. A missing
/// manifest lists nothing.
/// Error cases:
/// - the manifest exists but cannot be read, or a whole line in the window is not a valid listing
fn manifest_tail(dir: &Path, window: u64) -> anyhow::Result<(Vec<SegmentInfo>, bool)> {
    let path = dir.join(MANIFEST);
    let mut file = match fs::File::open(&path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), true)),
        Err(e) => return Err(e).with_context(|| format!("opening {}", path.display())),
    };
    let start = file.metadata().with_context(|| format!("reading {}", path.display()))?.len().saturating_sub(window);
    file.seek(SeekFrom::Start(start)).with_context(|| format!("reading {}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(window).read_to_end(&mut bytes).with_context(|| format!("reading {}", path.display()))?;
    let lines = &bytes[..bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1)];
    // A window that starts inside the manifest starts inside a line.
    let lines = match start {
        0 => lines,
        _ => lines.iter().position(|b| *b == b'\n').map_or(&[][..], |i| &lines[i + 1..]),
    };
    let listings = lines
        .split(|b| *b == b'\n')
        .filter(|line| !line.trim_ascii().is_empty())
        .map(|line| serde_json::from_slice(line).with_context(|| format!("a {} line", path.display())))
        .collect::<anyhow::Result<Vec<SegmentInfo>>>()?;
    Ok((listings.into_iter().rev().collect(), start == 0))
}

/// Truncates the log in `dir` so its last entry is the checkpoint at `seq` with `root`, or a journal MAC
/// right after it, dropping every later entry. The checkpoint's segment keeps its name and, when the checkpoint ends it,
/// its listing; otherwise the segment loses its listing and stands as the open one, exactly as if
/// its writer had stopped there. Later segment files and their listings are removed. The caller
/// must hold no open handles on the log: it drops its writer first. Only the segment holding the
/// command at `seq`, which holds every entry at `seq`, and those after it are read.
/// Error cases:
/// - the log cannot be read, or holds no checkpoint at `seq` with `root`
/// - a segment or the manifest cannot be rewritten
pub(crate) fn truncate_to_checkpoint(dir: &Path, seq: u64, root: &str) -> anyhow::Result<()> {
    let files = list_segments(dir)?;
    let first = files.iter().rposition(|(first_seq, _)| *first_seq <= seq).unwrap_or(0);
    let mut target: Option<(usize, u64)> = None;
    for (index, (_, path)) in files.iter().enumerate().skip(first) {
        let file = fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        let mut end = 0u64;
        let mut n = 0usize;
        while reader.read_until(b'\n', &mut line).context("reading segment")? > 0 {
            // A line a crash cut short past the checkpoint goes with the rest of what the cut drops.
            if target.is_some() && !line.ends_with(b"\n") {
                break;
            }
            ensure!(line.ends_with(b"\n"), "{} ends mid-line", path.display());
            let entry = parse_line(n, &line)?;
            // The journal MACs right after the checkpoint stay with it: they cover nothing past it.
            if target.is_some() && !matches!(entry, Some(LogEntry::Mac(_))) {
                break;
            }
            end += line.len() as u64;
            if target.is_some()
                || matches!(&entry, Some(LogEntry::Checkpoint(checkpoint)) if checkpoint.seq == seq && checkpoint.root == root)
            {
                target = Some((index, end));
            }
            n += 1;
            line.clear();
        }
        if target.is_some() {
            break;
        }
    }
    let Some((index, end)) = target else {
        bail!("the log in {} holds no checkpoint at seq {seq} with root {root}", dir.display());
    };
    cut_after(dir, &files, index, end)
}

/// Returns the lines of the rebuilt links that a cut back to the link at `seq` with `root` keeps, as their writer wrote
/// them and without their line breaks. Returns `None` when the log in `dir` holds no link at `seq` with `root` after
/// the command at `seq`.
///
/// The gate logs each link after the commands since its seq, so the cut drops it. The cut keeps the chain of links the
/// vault took on the way to that one. The chain starts at the last link at `seq` with `root`, in log order. Each link
/// before it is the last one at the seq and root its successor names as its parent. A challenge of those links' ranges
/// may still ask about them. The lines come in order of seq.
///
/// A link off that chain is left out. A link an outgoing key logged and never posted, before a promoted key signed it
/// again, is such a link, since the vault's record at its seq names the other signer. A last line a crash cut short,
/// which has no newline, counts for nothing.
/// Error cases:
/// - the log's segments cannot be listed or read, or a complete line does not parse
pub(crate) fn link_lines(dir: &Path, seq: u64, root: &str) -> anyhow::Result<Option<Vec<String>>> {
    let files = list_segments(dir)?;
    let first = files.iter().rposition(|(first_seq, _)| *first_seq <= seq).unwrap_or(0);
    // Each link the cut would drop at or before `seq`, in log order: its seq, root, parent and line.
    let (mut after, mut dropped) = (false, Vec::new());
    for (_, path) in &files[first..] {
        let file = std::fs::File::open(path).with_context(|| format!("opening log {}", path.display()))?;
        crate::log::read_lines(std::io::BufReader::new(file), |n, line| {
            if !line.ends_with(b"\n") {
                return Ok(());
            }
            match crate::log::parse_line(n, line)? {
                Some(LogEntry::Command(command)) => after |= command.sequenced.seq >= seq,
                Some(LogEntry::Link(link)) if after && link.work.checkpoint.seq <= seq => {
                    let checkpoint = link.work.checkpoint;
                    let root: B256 = checkpoint.root.parse().context("a link's root")?;
                    let text = std::str::from_utf8(&line[..line.len() - 1]).context("a link line that is no text")?;
                    dropped.push((checkpoint.seq, root, checkpoint.parent, text.to_owned()));
                }
                _ => {}
            }
            Ok(())
        })
        .with_context(|| format!("reading log {} for a link", path.display()))?;
    }
    let root: B256 = root.parse().context("the cut's root")?;
    let last_at = |at: u64, root: B256| dropped.iter().rev().find(|(seq, held, ..)| (*seq, *held) == (at, root));
    let mut chain = Vec::new();
    let mut next = last_at(seq, root);
    while let Some((at, _, parent, line)) = next {
        chain.push(line.clone());
        // Each parent stands at an earlier seq, so the walk ends, whatever a host wrote.
        let parent = parent.filter(|parent| parent.has_checkpoint && parent.seq < *at);
        next = parent.and_then(|parent| last_at(parent.seq, parent.root));
    }
    chain.reverse();
    Ok((!chain.is_empty()).then_some(chain))
}

/// Truncates the log in `dir` after the entries at `seq`, dropping every later entry. The entries at `seq` are the
/// command there and the lines after it up to the next command, as every copy of the outgoing log holds them. A link
/// line among them ends them, and a checkpoint entry at `seq` may be one of them (`log::LinkPlace`). The cut then
/// appends `lines`, the rebuilt links it keeps (`link_lines`), with the link at `seq` last. This is a takeover's cut to
/// a link (`standby::cut_marked`). Its start takes that link as the vault's checkpoint
/// (`journal::frontier`).
///
/// The command's segment loses its listing, if it has one, and stands as the open one, as if its writer had stopped
/// there. A cut a crash interrupts runs whole again.
/// Error cases:
/// - the log cannot be read, or holds no command at `seq`
/// - a segment or the manifest cannot be rewritten, or the lines cannot be appended and synced
pub(crate) fn truncate_to_link(dir: &Path, seq: u64, lines: &[String]) -> anyhow::Result<()> {
    let files = list_segments(dir)?;
    let first = files.iter().rposition(|(first_seq, _)| *first_seq <= seq).unwrap_or(0);
    let mut target = None;
    'files: for (index, (_, path)) in files.iter().enumerate().skip(first) {
        let mut reader = BufReader::new(fs::File::open(path).with_context(|| format!("opening {}", path.display()))?);
        let (mut read, mut end, mut n) = (Vec::new(), 0u64, 0usize);
        while reader.read_until(b'\n', &mut read).context("reading segment")? > 0 {
            if !read.ends_with(b"\n") {
                break;
            }
            let entry = parse_line(n, &read)?;
            match (&entry, target.is_some()) {
                // The entries at `seq` stay, as every copy of the outgoing log holds them. The cut's own links from
                // an earlier run, and the next command, end them.
                (Some(LogEntry::Command(_) | LogEntry::Link(_)), true) => break 'files,
                (Some(LogEntry::Command(command)), false) if command.sequenced.seq == seq => {
                    target = Some((index, end + read.len() as u64));
                }
                (_, true) => target = Some((index, end + read.len() as u64)),
                (_, false) => {}
            }
            end += read.len() as u64;
            n += 1;
            read.clear();
        }
        if target.is_some() {
            break;
        }
    }
    let Some((index, end)) = target else { bail!("the log in {} holds no command at seq {seq}", dir.display()) };
    cut_at(dir, &files, index, end, true)?;
    let path = &files[index].1;
    let mut file =
        fs::OpenOptions::new().append(true).open(path).with_context(|| format!("opening {}", path.display()))?;
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    std::io::Write::write_all(&mut file, text.as_bytes())
        .with_context(|| format!("appending the links to {}", path.display()))?;
    file.sync_all().with_context(|| format!("syncing {}", path.display()))?;
    sync_dir(dir)
}

/// Truncates the log in `dir` before its first command after the one at `seq`, keeping every entry at `seq`: a
/// promotion's cut back to its predecessor's last seal (`standby::cut_to_seal`), which is idempotent, so a restart
/// can run it again after a crash. A log whose last command is at `seq` is left as it is.
/// Error cases:
/// - the log cannot be read, or holds no command at `seq`
/// - a segment or the manifest cannot be rewritten
pub(crate) fn truncate_after_command(dir: &Path, seq: u64) -> anyhow::Result<()> {
    let files = list_segments(dir)?;
    let first = files.iter().rposition(|(first_seq, _)| *first_seq <= seq).unwrap_or(0);
    let mut found = false;
    for (index, (_, path)) in files.iter().enumerate().skip(first) {
        let file = fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let mut reader = BufReader::new(file);
        let (mut line, mut end, mut n) = (Vec::new(), 0u64, 0usize);
        while reader.read_until(b'\n', &mut line).context("reading segment")? > 0 {
            if !line.ends_with(b"\n") {
                break;
            }
            if let Some(LogEntry::Command(command)) = parse_line(n, &line)? {
                if found && command.sequenced.seq > seq {
                    return cut_after(dir, &files, index, end);
                }
                found |= command.sequenced.seq == seq;
            }
            end += line.len() as u64;
            n += 1;
            line.clear();
        }
        // The next command starts the next segment: this one ends the log.
        if found && index + 1 < files.len() {
            let len = fs::metadata(path).with_context(|| format!("reading {}", path.display()))?.len();
            return cut_after(dir, &files, index, len.min(end));
        }
    }
    ensure!(found, "the log in {} holds no command at seq {seq}", dir.display());
    Ok(())
}

/// Truncates the log in `dir`, whose segments are `files`, after the first `end` bytes of the segment at `index`,
/// dropping every later entry, as `truncate_to_checkpoint` describes. The caller holds no open handles on the log.
/// Error cases:
/// - a segment or the manifest cannot be read or rewritten
pub(crate) fn cut_after(dir: &Path, files: &[(u64, std::path::PathBuf)], index: usize, end: u64) -> anyhow::Result<()> {
    cut_at(dir, files, index, end, false)
}

/// Truncates as `cut_after` does. With `reopen`, the segment at `index` also loses its listing when it keeps every
/// byte. The segment a later line is appended to then stands as the open one.
/// Error cases:
/// - as `cut_after`
fn cut_at(dir: &Path, files: &[(u64, std::path::PathBuf)], index: usize, end: u64, reopen: bool) -> anyhow::Result<()> {
    let (target_first, target_path) = &files[index];
    let file_len = fs::metadata(target_path).with_context(|| format!("reading {}", target_path.display()))?.len();
    let trimmed = end != file_len;
    // First make the manifest consistent with the intended end state, so a crash from here on
    // leaves only states that open: the target's listing goes only when the segment is trimmed
    // (its bytes then differ from the listing) or reopened, and every later listing goes with its file.
    let manifest = fs::read_to_string(dir.join(MANIFEST)).unwrap_or_default();
    let listings: Vec<SegmentInfo> = manifest
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).context("parsing a manifest line"))
        .collect::<anyhow::Result<_>>()?;
    let kept: Vec<&SegmentInfo> = listings
        .iter()
        .filter(|listed| listed.first_seq < *target_first || (!trimmed && !reopen && listed.first_seq == *target_first))
        .collect();
    if kept.len() != listings.len() {
        let mut text = String::new();
        for listed in kept {
            text.push_str(&serde_json::to_string(listed).context("encoding a manifest line")?);
            text.push('\n');
        }
        // Durably install the replacement manifest before anything is deleted: the staged file
        // and its rename must survive a crash, or the repair marker cannot reconstruct it.
        let staged = dir.join(format!("{MANIFEST}.staging"));
        fs::write(&staged, text).with_context(|| format!("writing {}", staged.display()))?;
        let file = fs::File::open(&staged)?;
        file.sync_all().with_context(|| format!("syncing {}", staged.display()))?;
        fs::rename(&staged, dir.join(MANIFEST)).with_context(|| format!("linking {MANIFEST}"))?;
        sync_dir(dir)?;
    }
    // Newest first: each deletion leaves the remaining newest file last, and unlisted files may
    // stand last. A listed file is never deleted. A deletion another run already made is not an
    // error: the surgery is idempotent, so a restart can re-run it after a crash.
    for (_, path) in files.iter().skip(index + 1).rev() {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("removing {}", path.display())),
        }
    }
    if trimmed {
        let file = fs::OpenOptions::new().write(true).open(target_path)?;
        file.set_len(end).with_context(|| format!("truncating {}", target_path.display()))?;
        file.sync_all().with_context(|| format!("syncing {}", target_path.display()))?;
    }
    sync_dir(dir)
}

/// Forces the directory's entries to storage, so renames and removals survive a power loss.
/// Error cases:
/// - the directory cannot be opened or synced
fn sync_dir(dir: &Path) -> anyhow::Result<()> {
    fs::File::open(dir)
        .with_context(|| format!("opening {}", dir.display()))?
        .sync_all()
        .with_context(|| format!("syncing {}", dir.display()))
}
