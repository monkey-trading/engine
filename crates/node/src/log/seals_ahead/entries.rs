//! The seal reader's walk over the log's files.

use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::log::segments::list_segments;
use crate::log::{LogEntry, Stop, parse_line, read_lines};

/// Hands `visit` each entry of the log at `path` in order, until `stop` is set: from the segment
/// holding `from` in a segment directory, or the whole of a single file. A segment that is not a
/// regular file, such as a pipe, whose open could wait for a writer that never comes, ends the read.
/// Error cases:
/// - a file cannot be listed, opened or read, is not a regular file, or holds a line that is no entry
/// - `visit` fails, or `stop` is set (`Stop`)
pub(super) fn each_entry(
    path: &Path,
    from: u64,
    stop: &AtomicBool,
    mut visit: impl FnMut(LogEntry) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let files: Vec<PathBuf> = if path.is_dir() {
        let segments = list_segments(path)?;
        let first = segments.iter().rposition(|(first_seq, _)| *first_seq <= from).unwrap_or(0);
        segments.into_iter().skip(first).map(|(_, file)| file).collect()
    } else {
        vec![path.to_owned()]
    };
    for file in files {
        anyhow::ensure!(!stop.load(Ordering::Relaxed), Stop);
        anyhow::ensure!(fs::metadata(&file)?.is_file(), "{} is not a regular file", file.display());
        read_lines(BufReader::new(File::open(file)?), |n, line| {
            anyhow::ensure!(!stop.load(Ordering::Relaxed), Stop);
            match parse_line(n, line)? {
                Some(entry) => visit(entry),
                None => Ok(()),
            }
        })?;
    }
    Ok(())
}
