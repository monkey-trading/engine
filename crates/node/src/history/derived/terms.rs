//! How the deriver keeps the binary questions store (`BinaryTerms`) level with the commands the history index takes.
//! Where the store stops short of the command before the one the index takes, the deriver reads the log on the host
//! for the listings between. A store that holds no command starts at a daily snapshot (`terms_start`).

use std::path::Path;
use std::sync::atomic::Ordering;

use anyhow::{bail, ensure};
use tracing::{info, warn};

use super::{Deriver, terms_start};
use crate::history::binaries::BinaryTerms;
use crate::log::{CommandEntry, LogEntry, NotLocal, Stop};

impl Deriver {
    /// Folds `command`, which the index takes next, into the strikes' terms, after the log's commands between the
    /// store's last command and it.
    ///
    /// A read of the log that fails raises Warning `binary_terms_unwritten`. The store then writes nothing to its file
    /// until the next start (`BinaryTerms::hold`), which reads the commands that the read missed again. Strikes listed
    /// in those commands have no question until then. When the host no longer holds the log from the store's next
    /// command, no later start can read it either. The store then starts again as an empty store does, which also
    /// raises the Warning. When the history stops during the read, the command is not folded in, so the next start
    /// reads the log again from where the store stopped.
    pub(super) fn observe_terms(&self, command: &CommandEntry) {
        let Some(terms) = &self.terms else { return };
        let seq = command.sequenced.seq;
        let from = match terms.through() {
            Some(through) if seq <= through => return,
            Some(through) => through + 1,
            None => self.start_terms(terms, command),
        };
        let mut clean = true;
        if from < seq
            && let Some((dir, _)) = &self.log
        {
            let mut read = self.read_terms(terms, dir, from, seq);
            if read.as_ref().is_err_and(|e| e.is::<NotLocal>()) && !self.stop.load(Ordering::Acquire) {
                warn!(
                    alert = "binary_terms_unwritten",
                    "the log from seq {from} is no longer on the host, so the binary questions store starts again from \
                     a daily snapshot, and strikes listed before it that the store lacks have no question"
                );
                clean = false;
                let restart = self.start_terms(terms, command);
                read = if restart < seq { self.read_terms(terms, dir, restart, seq) } else { Ok(()) };
            }
            if self.stop.load(Ordering::Acquire) {
                return;
            }
            if let Err(e) = read {
                warn!(
                    alert = "binary_terms_unwritten",
                    "the strikes listed before seq {seq} cannot be read from the log, so nothing more is written to \
                     the binary questions file until the next start, which reads them again: {e:#}"
                );
                terms.hold();
            }
        }
        terms.fold(seq, command.events.as_deref().unwrap_or_default());
        if clean {
            terms.settle();
        }
    }

    /// Seeds `terms` from the engine that a store holding no command starts from, before `command`
    /// (`terms_start`), and returns the seq of the first command to read after that engine.
    fn start_terms(&self, terms: &BinaryTerms, command: &CommandEntry) -> u64 {
        let seq = command.sequenced.seq;
        let since = command.sequenced.ts.saturating_sub(terms.retention_ms());
        let log = self.log.as_ref().map(|(dir, _)| dir.as_path());
        let engine = terms_start(self.snapshots.as_deref(), log, seq, since);
        terms.seed(&engine);
        let from = engine.last_seq().map_or(0, |last| last + 1);
        info!(seq, from, "the binary questions store reads the log from seq {from}");
        from
    }

    /// Folds the listings of the log's commands in `dir`, from `from` up to the one before `seq`, into `terms`.
    /// Error cases:
    /// - the log cannot be read from `from`, which is `NotLocal` when only the archive holds it
    /// - the log lacks a seq in the range, as when a segment in the middle is gone, or ends before `seq`
    /// - the history stopped during the read
    fn read_terms(&self, terms: &BinaryTerms, dir: &Path, from: u64, seq: u64) -> anyhow::Result<()> {
        let mut next = from;
        let read = crate::log::read_from(dir, from, |entry| {
            if self.stop.load(Ordering::Acquire) {
                return Err(Stop.into());
            }
            let LogEntry::Command(logged) = entry else { return Ok(()) };
            let at = logged.sequenced.seq;
            if at < from {
                return Ok(());
            }
            ensure!(at == next, "the log lacks seqs {next} to {}", at - 1);
            if at >= seq {
                return Err(Stop.into());
            }
            terms.fold(at, logged.events.as_deref().unwrap_or_default());
            next = at + 1;
            Ok(())
        });
        match read {
            Err(e) if e.is::<Stop>() && !self.stop.load(Ordering::Acquire) => Ok(()),
            Err(e) => Err(e),
            Ok(()) => bail!("the log ends before seq {seq}, at seq {next}"),
        }
    }
}
