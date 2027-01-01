//! This module plans the history's recovery without writing anything. Writes are allowed only after the
//! authenticated log check and the custody preflight have passed.
//!
//! This module does not activate the authenticated index. `startup` activates it. `HistoryPlan::finish` runs once
//! writes are allowed. It opens the legacy index for writing, or repairs it.

use std::io::Read;
use std::path::PathBuf;

use anyhow::{Context, ensure};
use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags, OptionalExtension};

use crate::config::HistorySection;
use crate::history::store::{check_integrity, check_schema, expected_schema, harden};
use crate::history::{History, HistoryCheck, INDEX_FILE};
use crate::log::{CommandEntry, LogEntry, Offset};

pub(crate) struct HistoryPlan {
    dir: PathBuf,
    retention_ms: engine_core::types::Millis,
    progress: anyhow::Result<Option<CommandEntry>>,
    found: Option<bool>,
    authenticated: Option<crate::history::startup::Plan>,
    /// Whether `finish` opens the index without its integrity check. It is set only for a plan that `for_member` built
    /// and whose read-only read succeeded. That read checked the integrity of an existing file. When no file existed,
    /// the start creates one and does not check it.
    checked: bool,
    /// Where an index that holds nothing, or that is discarded, starts reading the log (`fresh_from`).
    fresh_from: Offset,
}

impl HistoryPlan {
    /// Plans the history's recovery without creating or changing any SQLite file, including the `-wal` and `-shm`
    /// files.
    /// Error cases:
    /// - the configured retention is invalid
    pub fn open(cfg: &HistorySection) -> anyhow::Result<Self> {
        Self::plan(cfg, false)
    }

    /// Plans recovery in the same way as `open`, for a rotation member's copy of the log.
    ///
    /// A member starts from its replica between its predecessor's last command and its own first command. The
    /// integrity check takes time linear in the index's size, so it must not run then. The plan therefore checks
    /// the index on its read-only connection when the member opens its copy. Nothing writes the index from then
    /// until the start, which skips the check. When the member has no index file, the plan finds none to check, and
    /// the start creates the file without a check. A damaged index plans its repair, in the same way as an index that
    /// `finish` finds damaged.
    /// Error cases:
    /// - as for `open`
    pub fn for_member(cfg: &HistorySection) -> anyhow::Result<Self> {
        Self::plan(cfg, true)
    }

    /// Plans recovery in the same way as `open`, and checks the index's integrity when `check` is set.
    /// Error cases:
    /// - as for `open`
    fn plan(cfg: &HistorySection, check: bool) -> anyhow::Result<Self> {
        let retention_ms = cfg.retention_ms()?;
        let path = cfg.dir.join(INDEX_FILE);
        let progress = (|| {
            if !path.exists() {
                return Ok(None);
            }
            let metadata = std::fs::metadata(&path).context("reading history database metadata")?;
            ensure!(metadata.is_file(), "history database is not a regular file");
            // SQLite may remove an existing WAL while it opens a main database of zero pages, even on a read-only
            // connection. Such a database must wait for a repair, once writes are authorized.
            ensure!(metadata.len() > 0, "history database is empty");
            validate_geometry(&path, metadata.len())?;
            // A read-only VFS without locks, in EXCLUSIVE mode, gives SQLite a private WAL index on the heap. SQLite
            // then reads committed WAL pages without creating or changing the original `-shm` file, unlike an
            // ordinary read-only open. The progress that the writer sees is checked again below. SQLite documents
            // this mode at https://sqlite.org/wal.html#noshm.
            let mut uri = reqwest::Url::from_file_path(std::path::absolute(&path)?)
                .map_err(|_| anyhow::anyhow!("history path is not absolute"))?;
            let has_wal =
                path.with_file_name(format!("{INDEX_FILE}-wal")).try_exists().context("checking history WAL")?;
            if has_wal {
                uri.query_pairs_mut().append_pair("vfs", "unix-none");
            } else {
                // SQLite may create an empty WAL even for an ordinary read-only open in WAL mode. With no existing
                // WAL, immutable mode reads the complete database from the main file alone.
                uri.query_pairs_mut().append_pair("immutable", "1");
            }
            let conn = Connection::open_with_flags(
                uri.as_str(),
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            if has_wal {
                conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
                    .context("disabling preflight close checkpoints")?;
                conn.pragma_update(None, "locking_mode", "exclusive").context("using a private read-only WAL index")?;
            }
            harden(&conn)?;
            check_schema(&conn, &expected_schema(), &path)?;
            if check {
                check_integrity(&conn, &path)?;
            }
            let progress: Option<(String, engine_core::types::Millis)> = conn
                .query_row("SELECT command, retention_ms FROM progress WHERE id = 0", [], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .optional()?;
            progress
                .map(|(command, retention)| {
                    ensure!(retention == retention_ms, "history retention differs from config");
                    serde_json::from_str(&command).context("reading history progress")
                })
                .transpose()
        })();
        let checked = check && progress.is_ok();
        let fresh_from = Offset::start_of(0);
        Ok(Self { dir: cfg.dir.clone(), retention_ms, progress, found: None, authenticated: None, checked, fresh_from })
    }

    /// Returns a plan for the authenticated index from `plan`. Recovery from a paired cache stays entirely separate
    /// from the legacy index's eager SQL integrity scan.
    /// Error cases:
    /// - the configured retention is invalid
    pub(crate) fn authenticated(plan: crate::history::startup::Plan) -> anyhow::Result<Self> {
        Ok(Self {
            dir: plan.history.dir.clone(),
            retention_ms: plan.history.retention_ms()?,
            progress: Ok(None),
            found: None,
            authenticated: Some(plan),
            checked: false,
            fresh_from: Offset::start_of(0),
        })
    }

    /// Finishes the plan with the replayed `log`, and returns the log and the history. The node calls this only
    /// after its own separate preflight has authorized every write to disk.
    /// Error cases:
    /// - the legacy index's recovery fails
    /// - activating the authenticated generation or catalog fails
    pub(crate) fn finish_with_log(
        mut self,
        log: crate::sequencer::ReplayedLog,
        key: std::sync::Arc<crate::tee::EnclaveKey>,
    ) -> anyhow::Result<(crate::sequencer::ReplayedLog, History)> {
        match self.authenticated.take() {
            Some(plan) => plan.activate(log, key),
            None => Ok((log, self.finish()?)),
        }
    }

    /// Compares `entry` with the index's last command.
    pub fn observe(&mut self, entry: &LogEntry) {
        if let (LogEntry::Command(command), Ok(Some(last))) = (entry, &self.progress)
            && command.sequenced.seq == last.sequenced.seq
        {
            // The command counts as the same however its seal is spelt, in the same way as the command prefix
            // reads it.
            self.found = Some(crate::log::same_command(command, last));
        }
    }

    /// Returns this plan, in which a new or discarded legacy index reads the log from the command at `seq`, not from
    /// the log's start. `None` means the log's start.
    ///
    /// When the log's oldest segments have left the host, `seq` is the first command from which the host's
    /// remaining segments can derive the index again (`archive::window::fresh_start`). The commands before it are
    /// past the index's retention.
    pub(crate) fn fresh_from(self, seq: Option<u64>) -> Self {
        Self { fresh_from: Offset::start_of(seq.unwrap_or(0)), ..self }
    }

    /// Returns whether the index resumes at or after `seq`, right after its last command. That requires the index to
    /// hold a last command, and the observed log to hold that command unchanged.
    pub(crate) fn resumes_from(&self, seq: u64) -> bool {
        self.found == Some(true) && self.last_seq().is_some_and(|last| last.saturating_add(1) >= seq)
    }

    /// Returns the seq of the last command that the index indexed, when it holds one that can be read.
    pub(crate) fn last_seq(&self) -> Option<u64> {
        self.progress.as_ref().ok().and_then(|last| last.as_ref()).map(|last| last.sequenced.seq)
    }

    /// Records the entry that the log in `dir` holds at the index's last command, when that command is at or before
    /// `seq`. Here `seq` is the checkpoint of the daily snapshot that a start began from, and the start observed
    /// only the log after it.
    ///
    /// The log's entry at that command's seq is compared with the index's last command (`observe`). An index whose last
    /// command the log still holds unchanged therefore resumes. An index whose last command cannot be read is discarded
    /// with the reason. That happens, for example, when the command is before the first segment on this host
    /// (`log::NotLocal`).
    pub(crate) fn observe_before(&mut self, dir: &std::path::Path, seq: u64) {
        let Ok(Some(last)) = &self.progress else { return };
        let at = last.sequenced.seq;
        if at > seq || self.found.is_some() {
            return;
        }
        match crate::daily_snapshots::entry_at(dir, crate::log::Offset::start_of(at)) {
            Ok(entry) => entry.iter().for_each(|entry| self.observe(entry)),
            Err(e) => self.progress = Err(e.context(format!("reading seq {at}, the last command the index took"))),
        }
    }

    /// Opens or repairs the legacy index. The caller calls this only after it has authorized writes to disk.
    /// Error cases:
    /// - the plan is for the authenticated index, which `finish_with_log` activates instead
    /// - SQLite cannot open the index
    /// - the repair fails
    pub fn finish(self) -> anyhow::Result<History> {
        ensure!(self.authenticated.is_none(), "paired history requires authorized log-bound activation");
        let section = HistorySection {
            dir: self.dir,
            retention: std::time::Duration::from_millis(u64::try_from(self.retention_ms)?),
            marks: None,
        };
        let mut check = HistoryCheck::open_with(&section, !self.checked)?.fresh_from(self.fresh_from);
        match self.progress {
            Err(reason) => check.opened = Err(reason),
            Ok(expected) => {
                check.opened = check.opened.and_then(|(writer, actual)| {
                    ensure!(actual.as_ref() == expected.as_ref(), "history progress changed during preflight");
                    Ok((writer, actual))
                });
                check.found = self.found;
                if self.found == Some(true)
                    && let Some(last) = expected
                {
                    check.observe(&LogEntry::Command(last));
                }
            }
        }
        check.finish()
    }
}

/// Checks the database file's header and size without SQLite, before SQLite opens the file.
///
/// SQLite's Unix VFS treats a one-byte file as zero bytes. Its pager also narrows the page count to a `u32`. When
/// SQLite reads the file as zero pages for either reason, it can unlink recovery evidence, even during a
/// read-only open.
/// Error cases:
/// - the file cannot be opened
/// - the file's 100-byte header cannot be read
/// - the header does not start with SQLite's magic string
/// - the header specifies an invalid page size
/// - the file is smaller than one page
/// - the file holds `u32::MAX` pages or more, which SQLite's pager cannot count
fn validate_geometry(path: &std::path::Path, len: u64) -> anyhow::Result<()> {
    let mut header = [0; 100];
    std::fs::File::open(path)?.read_exact(&mut header).context("reading history database header")?;
    ensure!(&header[..16] == b"SQLite format 3\0", "invalid history database header");
    let encoded = u16::from_be_bytes([header[16], header[17]]);
    let page_size = if encoded == 1 { 65_536_u64 } else { u64::from(encoded) };
    ensure!((512..=65_536).contains(&page_size) && page_size.is_power_of_two(), "invalid history page size");
    ensure!(len >= page_size, "history database is smaller than one page");
    ensure!(len.div_ceil(page_size) < u64::from(u32::MAX), "history database page count exceeds SQLite limit");
    Ok(())
}

#[cfg(test)]
mod tests;
