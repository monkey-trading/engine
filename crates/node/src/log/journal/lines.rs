//! The lines a journal MAC binds: the bytes of every line, its break included, from the `mac` line before it, that line
//! included, or from the log's start, through the line before the MAC, whatever segments they are in, so a copy cut
//! into segments otherwise binds the same lines. A reader takes them from the bytes it reads and the writer from the
//! bytes it appends, so a MAC that verifies binds every line between it and the MAC before it, one the host inserted,
//! removed or rewrote, `signer` and `mac` lines included, and not only the commands and checkpoints its seal link
//! chains.

use std::path::Path;

use engine_core::eip712::B256;
use sha2::{Digest as _, Sha256};

use crate::log::LogEntry;

/// How many segments before a read's first one it looks through for the last `mac` line, which a segment holds unless
/// a batch outgrew the segments, or the log is from before the journal.
const SEGMENTS: usize = 3;

/// The longest line a `mac` entry takes, however it is spelt: longer lines are no MAC's.
const MAC_LINE_BYTES: usize = 256;

/// The running digest of a log's lines since its last `mac` line, that line included.
#[derive(Clone, Default)]
pub(crate) struct Lines {
    /// `None` while unknown: a read that began after the `mac` line before it, which it could not find, and has read
    /// none since.
    running: Option<Sha256>,
}

impl Lines {
    /// The lines of a log read from its start.
    pub(crate) fn from_start() -> Self {
        Self { running: Some(Sha256::new()) }
    }

    /// The lines of a read that begins with the segment after `before`, the paths of the segments before it, oldest
    /// first, the first of which starts the log when `log_starts`: those since the last `mac` line in the newest
    /// `SEGMENTS` of them, or since the log's start when they are all of it; unknown when none holds one, or one
    /// cannot be read.
    pub(crate) fn before(before: &[&Path], log_starts: bool) -> Self {
        let from = before.len().saturating_sub(SEGMENTS);
        let mut later = Vec::new();
        for path in before[from..].iter().rev() {
            let Ok(bytes) = std::fs::read(path) else { return Self::default() };
            let lines: Vec<&[u8]> =
                bytes.split_inclusive(|byte| *byte == b'\n').filter(|l| l.ends_with(b"\n")).collect();
            if let Some(at) = lines.iter().rposition(|line| is_mac(line)) {
                let mut running = Sha256::new();
                lines[at..].iter().for_each(|line| running.update(line));
                later.iter().rev().for_each(|bytes: &Vec<u8>| running.update(bytes));
                return Self { running: Some(running) };
            }
            later.push(lines.concat());
        }
        if from == 0 && log_starts {
            let mut start = Self::from_start();
            if let Some(running) = &mut start.running {
                later.iter().rev().for_each(|bytes| running.update(bytes));
            }
            return start;
        }
        Self::default()
    }

    /// The lines of a read that begins with the segment starting at `first_seq` in `dir` (`before`).
    /// Error cases:
    /// - the directory cannot be listed
    pub(crate) fn before_segment(dir: &Path, first_seq: u64) -> anyhow::Result<Self> {
        let files = crate::log::segments::list_segments(dir)?;
        let log_starts = files.first().is_some_and(|(seq, _)| *seq == 0);
        let before: Vec<&Path> =
            files.iter().filter(|(seq, _)| *seq < first_seq).map(|(_, path)| path.as_path()).collect();
        Ok(Self::before(&before, log_starts))
    }

    /// Takes the next complete line, `line`, its break included, a `mac`'s when `mac`; for a `mac`'s, returns the
    /// digest of the lines before it, which that MAC binds, if known.
    pub(crate) fn take(&mut self, line: &[u8], mac: bool) -> Option<B256> {
        let before = if mac {
            let before = self.digest();
            self.running = Some(Sha256::new());
            before
        } else {
            None
        };
        if let Some(running) = &mut self.running {
            running.update(line);
        }
        before
    }

    /// The digest of the lines taken since the last `mac` line, that line included: what a MAC appended next binds,
    /// and what an end the sealed keys name binds through its last line.
    pub(crate) fn digest(&self) -> Option<B256> {
        self.running.clone().map(|running| B256::from(<[u8; 32]>::from(running.finalize())))
    }
}

/// Whether `line` is a `mac` entry's, as a reader parses it.
fn is_mac(line: &[u8]) -> bool {
    line.len() <= MAC_LINE_BYTES && matches!(serde_json::from_slice(line), Ok(LogEntry::Mac(_)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha(bytes: &[u8]) -> B256 {
        B256::from(<[u8; 32]>::from(Sha256::digest(bytes)))
    }

    const MAC: &[u8] = b"{\"entry\":\"mac\",\"tag\":\"00\"}\n";

    /// A MAC's line restarts the digest, which then takes that line, and the lines before it are what that MAC binds.
    #[test]
    fn a_mac_binds_the_lines_since_the_mac_before_it_that_line_included() {
        let mut lines = Lines::from_start();
        assert_eq!(lines.take(b"a\n", false), None);
        assert_eq!(lines.take(MAC, true), Some(sha(b"a\n")), "known from the start");
        lines.take(b"b\n", false);
        assert_eq!(lines.take(MAC, true), Some(sha(&[MAC, b"b\n"].concat())), "known after a MAC");
        assert_eq!(Lines::default().take(MAC, true), None, "unknown before any MAC");
    }

    /// A read that begins at a segment takes the lines since the last MAC in the segments before it, however the log is
    /// cut, as a read of them all does; with no MAC in them, the log's lines when they start it, or none.
    #[test]
    fn a_read_from_a_segment_takes_the_lines_since_the_last_mac_before_it() {
        let dir = crate::test_support::scratch_dir("journal-lines");
        std::fs::create_dir_all(&dir).unwrap();
        let (first, second) = (dir.join("first"), dir.join("second"));
        let long = format!("{}\n", "x".repeat(4096));
        std::fs::write(&first, [b"a\n", MAC, long.as_bytes()].concat()).unwrap();
        std::fs::write(&second, b"c\n").unwrap();
        let mut whole = Lines::from_start();
        for line in [&b"a\n"[..], MAC, long.as_bytes(), b"c\n"] {
            whole.take(line, line == MAC);
        }
        let after = Lines::before(&[&first, &second], false);
        assert_eq!(after.digest(), whole.digest(), "the same lines as a read of both");
        assert_eq!(after.digest(), Some(sha(&[MAC, long.as_bytes(), b"c\n"].concat())));
        assert_eq!(Lines::before(&[&second], false).digest(), None, "no MAC before");
        assert_eq!(Lines::before(&[&second], true).digest(), Some(sha(b"c\n")), "the log's lines");
        assert_eq!(Lines::before(&[&dir.join("absent")], true).digest(), None, "a segment it cannot read");
    }
}
