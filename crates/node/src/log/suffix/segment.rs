//! One physical segment of a suffix recovery, decoded as `Segment::read` decodes it, its checkpoint boundary withheld.

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

use anyhow::{Context, ensure};

use super::CatalogBoundary;
use crate::log::catalog::CheckpointLocator;
use crate::log::checked::{self, CheckedChunks};
use crate::log::journal::lines::Lines;
use crate::log::segments::{Segment, command_seq, segment_name};
use crate::log::{LogEntry, Offset, SegmentInfo, offset_of, parse_line};

/// Decodes one physical segment and hashes exactly those bytes; the boundary prefix is withheld. An
/// unlisted segment's last line with no break, which a crash while appending leaves, is left out, as
/// `Segment::read` leaves it. `lines` takes each line as `Segment::read` takes it.
/// Error cases:
/// - IO, exact prefix framing/hash, completed descriptors, or replay validation fails
pub(super) fn recover_segment(
    dir: &Path,
    first_seq: u64,
    listed: Option<&SegmentInfo>,
    boundary: Option<&CatalogBoundary>,
    (last, lines): (&mut Option<Offset>, &mut Lines),
    visit: &mut impl FnMut(LogEntry) -> anyhow::Result<()>,
) -> anyhow::Result<Segment> {
    let path = dir.join(segment_name(first_seq));
    let mut input: Box<dyn BufRead> = match listed {
        Some(info) => Box::new(BufReader::new(CheckedChunks::open(&path, checked::check(&path, info)?, 0)?)),
        None => Box::new(BufReader::new(File::open(&path)?)),
    };
    let mut segment = Segment::empty(first_seq);
    let mut boundary_seen = boundary.is_none();
    let mut line = Vec::new();
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        if !line.ends_with(b"\n") {
            ensure!(listed.is_none(), "suffix segment ends mid-line");
            segment.torn = line.len() as u64;
            break;
        }
        let start = segment.bytes;
        let mut entry = parse_line(0, &line)?;
        let before = lines.take(&line, matches!(entry, Some(LogEntry::Mac(_))));
        if let Some(LogEntry::Mac(mac)) = &mut entry {
            mac.lines = before;
        }
        if let Some(entry) = &entry {
            if segment.commands == 0 {
                ensure!(command_seq(entry) == Some(first_seq), "suffix segment first command mismatch");
            }
            if !matches!(entry, LogEntry::Command(_)) {
                ensure!(last.is_some_and(|last| last.index < u32::MAX), "suffix offset overflow");
            }
            *last = Some(offset_of(*last, entry)?);
            if let LogEntry::Checkpoint(checkpoint) = entry {
                segment.checkpoints.push(CheckpointLocator {
                    segment_first_seq: first_seq,
                    offset: (*last).context("checkpoint before command")?,
                    start,
                    end: start + line.len() as u64,
                    checkpoint: checkpoint.clone(),
                });
            }
        }
        segment.record(&line, entry.as_ref().and_then(command_seq));
        if !boundary_seen {
            let boundary = boundary.expect("a withheld prefix has a boundary");
            ensure!(segment.bytes <= boundary.checkpoint.end, "checkpoint boundary is not a physical line end");
            if segment.bytes == boundary.checkpoint.end {
                ensure!(
                    start == boundary.checkpoint.start && *last == Some(boundary.checkpoint.offset),
                    "checkpoint offset/framing mismatch"
                );
                ensure!(
                    matches!(&entry, Some(LogEntry::Checkpoint(c)) if c == &boundary.checkpoint.checkpoint),
                    "checkpoint entry mismatch"
                );
                ensure!(segment.info() == boundary.prefix.info, "boundary prefix bytes mismatch");
                boundary_seen = true;
            }
            continue;
        }
        // No claimed-seq comparison may discard a physical entry after the boundary.
        if let Some(entry) = entry {
            visit(entry)?;
        }
    }
    ensure!(boundary_seen, "checkpoint boundary missing");
    if let Some(info) = listed {
        ensure!(segment.info() == *info, "completed suffix descriptor mismatch");
    }
    if segment.commands == 0 {
        ensure!(last.map_or(0, |last| last.seq.saturating_add(1)) == first_seq, "empty suffix segment name");
    }
    Ok(segment)
}
