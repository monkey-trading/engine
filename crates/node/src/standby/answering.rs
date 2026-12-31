//! This module keeps the standby's copy of the log handed to the availability responder for as long as the copy is
//! open. The responder answers from the copy while it is open, and from none while a cut or a takeover has it closed.

use std::path::{Path, PathBuf};

use crate::availability::{Feed, HandedLog, LogSource};
use crate::log::LogWriter;

/// The standby's copy of the log, open for writing and handed to the availability responder.
pub(super) struct AnsweredCopy {
    /// Declared before the writer, so a drop takes the copy back from the responder before the writer closes it.
    handed: HandedLog,
    writer: LogWriter,
    dir: PathBuf,
    feed: Feed,
}

impl AnsweredCopy {
    /// Hands the copy that `writer` holds open in `dir` to the responder through `feed`.
    pub(super) fn new(dir: &Path, writer: LogWriter, feed: &Feed) -> Self {
        let log = LogSource::copy(dir.to_path_buf(), writer.subscribe_manifest());
        Self { handed: HandedLog::new(feed, log), writer, dir: dir.to_path_buf(), feed: feed.clone() }
    }

    /// Returns the writer that holds the copy open.
    pub(super) fn writer(&mut self) -> &mut LogWriter {
        &mut self.writer
    }

    /// Closes the copy, then runs `reopen`, which opens it again, and hands the reopened copy to the responder. The
    /// responder holds no copy while `reopen` runs. Returns the reopened copy with what `reopen` returns beside its
    /// writer.
    /// Error cases:
    /// - `reopen` fails. The copy then stays closed, and the responder holds no copy.
    pub(super) fn reopen<T>(
        self,
        reopen: impl FnOnce() -> anyhow::Result<(LogWriter, T)>,
    ) -> anyhow::Result<(Self, T)> {
        let Self { handed, writer, dir, feed } = self;
        drop(handed);
        drop(writer);
        let (writer, value) = reopen()?;
        Ok((Self::new(&dir, writer, &feed), value))
    }
}
