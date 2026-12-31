//! Appending entries: each entry's line, and the open segment's bookkeeping for it. A command whose
//! events are already encoded (`EncodedCommand`) goes through the same path as a typed entry.

use anyhow::{Context, ensure};

use crate::log::catalog::CheckpointLocator;
use crate::log::segments::MAX_SEGMENT_BYTES;
use crate::log::{Checkpoint, LogEntry, LogWriter, Offset};

/// What an appended line holds, as the segment's bookkeeping reads it.
#[derive(Clone, Copy)]
enum Appended<'a> {
    Command(u64),
    Checkpoint(&'a Checkpoint),
    /// A journal MAC, which leaves the open segment's last checkpoint where a cache may stand.
    Mac,
    /// A withdrawal, seal or signer key: an entry the segment keeps no record of.
    Other,
}

impl LogWriter {
    /// Whether an entry other than a command has a place yet: the open segment holds a command for it to
    /// follow. A log reopened after a crash during rotation may end with a listed segment, which is
    /// never written again, and nothing, or an empty segment, after it; the entry then waits for the
    /// next command, which starts the segment.
    pub(crate) fn takes_non_command(&self) -> bool {
        self.open.as_ref().is_some_and(|(segment, _)| segment.commands > 0)
    }

    /// Buffers one entry as a JSON line, and returns its offset. A command first completes the
    /// current segment if it is full, by its commands or by its line's bytes (`MAX_SEGMENT_BYTES`).
    /// Error cases:
    /// - completing the current segment or starting a new one fails
    /// - a withdrawal or checkpoint comes before any command in this segment, including a
    ///   segment recovery found created and still empty
    /// - the entry cannot be encoded
    pub fn append(&mut self, entry: &LogEntry) -> anyhow::Result<Offset> {
        let mut line = serde_json::to_vec(entry).context("encoding log entry")?;
        line.push(b'\n');
        let appended = match entry {
            LogEntry::Command(command) => Appended::Command(command.sequenced.seq),
            LogEntry::Checkpoint(checkpoint) => Appended::Checkpoint(checkpoint),
            LogEntry::Mac(_) => Appended::Mac,
            LogEntry::Withdrawal(_) | LogEntry::Pq(_) | LogEntry::Signer(_) | LogEntry::Link(_) => Appended::Other,
        };
        self.append_line(appended, &line)
    }

    /// `append` for a command whose events are already encoded: the same line, built around them.
    /// Error cases:
    /// - as `append`
    #[cfg(test)]
    pub(crate) fn append_command(&mut self, command: &crate::log::EncodedCommand) -> anyhow::Result<Offset> {
        self.append_command_line(command.sequenced.seq, &command.line()?)
    }

    /// `append` for the command at `seq` whose events are already encoded, as its line, `EncodedCommand::line`: the
    /// sequencer reads the line's length first, to end the open segment with a journal MAC when the command starts
    /// the next.
    /// Error cases:
    /// - as `append`
    pub(crate) fn append_command_line(&mut self, seq: u64, line: &[u8]) -> anyhow::Result<Offset> {
        self.append_line(Appended::Command(seq), line)
    }

    /// Whether a command whose line is `bytes` long completes the open segment and starts the next: the
    /// open one holds `segment_commands` commands, or would pass `MAX_SEGMENT_BYTES` with the line. The
    /// sequencer ends the open segment with a journal MAC first, so no listed segment ends past one.
    pub(crate) fn starts_segment(&self, bytes: u64) -> bool {
        self.open.as_ref().is_some_and(|(segment, _)| self.full(segment.commands, segment.bytes, bytes))
    }

    /// The first seq of the segment the writer appends to, if one is open.
    pub(crate) fn open_segment(&self) -> Option<u64> {
        self.open.as_ref().map(|(segment, _)| segment.first_seq)
    }

    /// Whether a segment holding `commands` commands in `bytes` bytes is full for a command line of `line` bytes.
    fn full(&self, commands: u64, bytes: u64, line: u64) -> bool {
        commands >= self.segment_commands || (commands > 0 && bytes + line > MAX_SEGMENT_BYTES)
    }

    /// Buffers `line`, the entry `appended` describes, and returns its offset.
    /// Error cases:
    /// - as `append`
    fn append_line(&mut self, appended: Appended<'_>, line: &[u8]) -> anyhow::Result<Offset> {
        ensure!(!self.listing_unsettled, "the open segment's listing may be durable, so nothing is appended to it");
        let offset = match appended {
            Appended::Command(seq) => Offset::start_of(seq),
            _ => self.last.context("log entry before the first command of its segment")?.next(),
        };
        if let Appended::Command(seq) = appended
            && self
                .open
                .as_ref()
                .is_none_or(|(segment, _)| self.full(segment.commands, segment.bytes, line.len() as u64))
        {
            self.start_segment(seq)?;
        }
        let (segment, out) = self.open.as_mut().context("log entry before the first command of its segment")?;
        // Every segment starts with a command, which the open check requires. A segment a crash left
        // linked and empty is open here with no command, and its predecessor is already listed.
        ensure!(
            matches!(appended, Appended::Command(_)) || segment.commands > 0,
            "log entry before the first command of its segment"
        );
        self.unsynced = true;
        self.appended += 1;
        self.appended_bytes += line.len() as u64;
        self.lines.take(line, matches!(appended, Appended::Mac));
        out.push(line);
        if let Appended::Checkpoint(checkpoint) = appended {
            segment.checkpoints.push(CheckpointLocator {
                segment_first_seq: segment.first_seq,
                offset,
                start: segment.bytes,
                end: segment.bytes + line.len() as u64,
                checkpoint: checkpoint.clone(),
            });
        }
        segment.record(
            line,
            match appended {
                Appended::Command(seq) => Some(seq),
                _ => None,
            },
        );
        let at_checkpoint = matches!(appended, Appended::Checkpoint(_))
            .then(|| crate::log::ActivePrefix { info: segment.info(), last: offset });
        self.last = Some(offset);
        match (at_checkpoint, appended) {
            (Some(at), _) => self.at_checkpoint = Some(at),
            (None, Appended::Mac) => {}
            (None, _) => self.at_checkpoint = None,
        }
        Ok(offset)
    }
}
