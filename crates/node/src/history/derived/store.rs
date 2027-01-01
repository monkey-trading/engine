//! This module stores each command's derived rows on disk for the history's retention.
//!
//! Rows leave memory after a while (`DerivedRows`). The financing and payout endpoints can still prove a row that
//! the history lists, by reading it from these files. The history writes a command's rows as it indexes the command.
//! A rotation member's replica writes them as it follows, and leaves alone a file that already holds a command's
//! rows. The member's index then finds the rows at its turn.
//!
//! A command has one file for each kind of row it derived:
//!
//! - `<seq>.rows` holds its financing rows;
//! - `<seq>.payouts` holds its settlements' payouts.
//!
//! Each file holds the command's timestamp, its row count and its rows. The files sit in `<history.dir>/financing/`. A
//! rollover's file is about 18 MB at 440k rows. A payouts file is 5.6 MB at 100k holders. One command pays that many
//! holders only in protocol versions `V107` and `V108`. In protocol version `V109` and later, a command pays at most
//! 50k holders.
//!
//! The host holds the files. A reader therefore accepts a file's rows only once they give the roots that the log
//! holds for the command (`Derived::checked`). A rebuild of an authenticated history generation writes the rows of
//! its own replay (`keep`), which rewrites a damaged file.
//!
//! This module does not derive the rows of the commands that the history indexes. `derived` supplies them from the
//! engine. `RowsStore::derive_retained` replays the log itself only to fill a replica's store.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, ensure};
use engine_core::binary::BinaryPayoutRow;
use engine_core::financing::FinancingRow;
use engine_core::types::{AccountId, Millis};
use engine_core::{DerivedOutput, Fixed};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tracing::warn;

use crate::daily_snapshots::Listed;
use crate::history::derived::{Derived, apply_logged, covered, engine_from};
use crate::log::{CommandEntry, LogEntry, LogReader, Manifest, Offset, SegmentedLog, Stop};
use crate::paced::Paced;

/// The name of the directory, under the history's own, that holds the files.
const DIR: &str = "financing";
/// The length of a file's header in bytes, 24. The header holds the magic, the command's timestamp and the row
/// count, 8 bytes each.
const HEADER: usize = 24;

/// A kind of derived row. Each command's rows of one kind are stored in one file.
trait Stored: Sized {
    /// The file's extension. `MAGIC` is the file's magic, and `SIZE` is one row's length in bytes.
    const EXTENSION: &str;
    const MAGIC: &[u8; 8];
    const SIZE: usize;

    /// Appends the row's bytes.
    fn put(&self, bytes: &mut Vec<u8>);

    /// Returns the row whose bytes are `bytes`, which are `SIZE` long.
    fn take(bytes: &[u8]) -> Self;
}

impl Stored for FinancingRow {
    const EXTENSION: &str = "rows";
    const MAGIC: &[u8; 8] = b"engrows1";
    /// A row is 40 bytes long. It holds the account's 20 bytes, the market's 4 and the amount's 16, each big-endian.
    const SIZE: usize = 40;

    fn put(&self, bytes: &mut Vec<u8>) {
        bytes.extend_from_slice(&self.account.0);
        bytes.extend_from_slice(&self.market.to_be_bytes());
        bytes.extend_from_slice(&self.amount.to_be_bytes());
    }

    fn take(bytes: &[u8]) -> Self {
        FinancingRow {
            account: AccountId(bytes[..20].try_into().expect("20 bytes")),
            market: u32::from_be_bytes(bytes[20..24].try_into().expect("4 bytes")),
            amount: Fixed::from_raw(i128::from_be_bytes(bytes[24..40].try_into().expect("16 bytes"))),
        }
    }
}

impl Stored for BinaryPayoutRow {
    const EXTENSION: &str = "payouts";
    const MAGIC: &[u8; 8] = b"engpays1";
    /// A row is 56 bytes long. It holds the account's 20 bytes, the market's 4, the contracts' 16 and the payout's
    /// 16, each big-endian.
    const SIZE: usize = 56;

    fn put(&self, bytes: &mut Vec<u8>) {
        bytes.extend_from_slice(&self.account.0);
        bytes.extend_from_slice(&self.market.to_be_bytes());
        bytes.extend_from_slice(&self.qty.to_be_bytes());
        bytes.extend_from_slice(&self.payout.to_be_bytes());
    }

    fn take(bytes: &[u8]) -> Self {
        let fixed = |at: usize| Fixed::from_raw(i128::from_be_bytes(bytes[at..at + 16].try_into().expect("16 bytes")));
        BinaryPayoutRow {
            account: AccountId(bytes[..20].try_into().expect("20 bytes")),
            market: u32::from_be_bytes(bytes[20..24].try_into().expect("4 bytes")),
            qty: fixed(24),
            payout: fixed(40),
        }
    }
}

/// The derived rows of the commands that the history indexed, by seq, and the last rows that a read checked against
/// the log.
pub(crate) struct RowsStore {
    dir: PathBuf,
    retention_ms: Millis,
    /// The directory of the node's daily snapshots, from which a derivation starts (`derive_through`).
    snapshots: Option<PathBuf>,
    checked: Mutex<Option<(u64, Derived)>>,
    /// A single permit, held by the read whose turn it is to call `derived_at` (`turn`).
    gate: Arc<Semaphore>,
}

impl RowsStore {
    /// Returns the store under `history_dir`. The store holds a command's rows for `retention_ms` from the command's
    /// timestamp, in the same way as the history holds its rows.
    pub(crate) fn new(history_dir: &Path, retention_ms: Millis) -> Self {
        let (dir, gate) = (history_dir.join(DIR), Arc::new(Semaphore::new(1)));
        Self { dir, retention_ms, snapshots: None, checked: Mutex::default(), gate }
    }

    /// Returns this store, whose derivations start from the daily snapshots in `dir`, when `dir` is given.
    pub(crate) fn with_snapshots(self, dir: Option<PathBuf>) -> Self {
        Self { snapshots: dir, ..self }
    }

    /// Returns the directory of the node's daily snapshots, if derivations start from them.
    pub(crate) fn snapshots(&self) -> Option<&Path> {
        self.snapshots.as_deref()
    }

    /// Waits for the turn to read from this store, because `derived_at` serves one read at a time. A reader takes
    /// this turn before any permit that the log's other readers share. Readers waiting for the turn therefore hold
    /// no such permit.
    pub(crate) async fn turn(&self) -> OwnedSemaphorePermit {
        self.gate.clone().acquire_owned().await.expect("the store's gate is never closed")
    }

    /// Writes `rows`, the derived rows of the command at `seq` timestamped `ts`, over any file for `seq`. It then
    /// removes the files of commands timestamped more than the retention before `ts` (`prune`).
    /// Error cases:
    /// - the directory cannot be created
    /// - the lock file cannot be created or locked
    /// - a file cannot be written (`write_file`)
    /// - the directory or its parent cannot be synced
    /// - the old files cannot be pruned (`prune`)
    pub(crate) fn record(&self, seq: u64, ts: Millis, rows: &DerivedOutput) -> anyhow::Result<()> {
        self.write(seq, ts, rows, true)
    }

    /// Writes the rows that a replay derived for the command at `seq` timestamped `ts`. The history's rebuilds and a
    /// replica's replay write rows this way. A file that already holds the rows is left alone. A failure raises a
    /// Warning and leaves the rows to the next replay.
    pub(crate) fn keep(&self, seq: u64, ts: Millis, rows: &DerivedOutput) {
        if !self.holds(seq, ts, rows)
            && let Err(e) = self.record_unsynced(seq, ts, rows)
        {
            warn!(
                alert = "financing_rows_unstored",
                seq, "the financing and payout reads cannot prove these rows: {e:#}"
            );
        }
    }

    /// Applies the log in `dir`, through the command at `through`, to an engine of its own, and stores each
    /// command's rows (`keep`). Each command is checked against its logged events (`apply_logged`). The work stops
    /// once `stop` is set.
    ///
    /// The result is the rows that a whole replay of the log would have left in the store. A replica that applied
    /// only the commands after `through` needs them. The store holds a command's rows for its retention. The engine
    /// therefore starts at a daily snapshot timestamped more than the retention before `through`'s command, or else
    /// at genesis. `engine_from` chooses the snapshot. The engine reads only the log after its start.
    ///
    /// Returns the number of commands whose rows it passed to `keep`. That number includes a command whose rows
    /// `keep` failed to write, because `keep` only raises a Warning. Returns `None` in three cases:
    ///
    /// - the engine is empty and the log starts past genesis, which no empty engine can apply;
    /// - `stop` ended the derivation;
    /// - the log ends before `through`.
    ///
    /// Error cases:
    /// - the log cannot be read, including from where the engine starts (`log::NotLocal` before the first segment
    ///   on this host)
    /// - a command does not apply
    /// - a command logs no events
    /// - a command logs events that differ from the engine's
    /// - a count in a command's events does not fit this machine's words
    /// - the number of a command's rows is not the number that its events cover
    #[cfg(test)]
    pub(crate) fn derive_through(&self, dir: &Path, through: u64, stop: &AtomicBool) -> anyhow::Result<Option<u64>> {
        let stamped = match self.snapshots {
            Some(_) => match crate::daily_snapshots::entry_at(dir, Offset::start_of(through))? {
                Some(LogEntry::Command(command)) => Some(command.sequenced.ts),
                _ => None,
            },
            None => None,
        };
        self.derive_retained(dir, (through, stamped), stop)
    }

    /// Derives rows in the same way as `derive_through`, except for which snapshots `engine_from` may start from.
    /// When `now` is given, a snapshot fits when both of these hold:
    ///
    /// - its seq is before `through`;
    /// - its timestamp is more than the retention before `now`.
    ///
    /// `now` is the timestamp of the log's newest command. When `now` is `None`, no snapshot fits, and the engine
    /// starts at genesis.
    ///
    /// The rows of the commands before the snapshot that `engine_from` starts from are past the retention. A copy of
    /// the log that the local window trimmed also holds the log from the same snapshot on (`archive::window::Floors`),
    /// not from an earlier one.
    /// Error cases:
    /// - as for `derive_through`
    pub(crate) fn derive_retained(
        &self,
        dir: &Path,
        (through, now): (u64, Option<Millis>),
        stop: &AtomicBool,
    ) -> anyhow::Result<Option<u64>> {
        let kept_from = now.map(|ts| ts.saturating_sub(self.retention_ms));
        let before = |listing: &Listed| listing.seq < through && kept_from.is_some_and(|from| listing.ts < from);
        let mut engine = engine_from(self.snapshots(), before);
        let from = engine.last_seq().map_or(0, |last| last + 1);
        let (mut kept, mut ended) = (0u64, None);
        SegmentedLog::read_span_ahead(dir, from, |entry| {
            if stop.load(Ordering::Acquire) {
                return Err(Stop.into());
            }
            let LogEntry::Command(command) = entry else { return Ok(()) };
            let seq = command.sequenced.seq;
            if seq < from {
                return Ok(());
            }
            if engine.last_seq().is_none() && seq != 0 {
                return Err(Stop.into());
            }
            // The rows match what a whole replay would leave only when every command gives the events it logged. The
            // engine starts from a snapshot that the host holds, so those events are the only check on the engine.
            ensure!(command.events.is_some(), "seq {seq} logs no events, against which its rows are checked");
            let events = apply_logged(&mut engine, &command)?;
            if let Some(derived) = Derived::of(seq, &events, engine.take_derived())? {
                self.keep(seq, command.sequenced.ts, &derived.rows);
                kept += 1;
            }
            if seq >= through {
                ended = Some(kept);
                return Err(Stop.into());
            }
            Ok(())
        })?;
        Ok(ended)
    }

    /// Writes rows in the same way as `record`, without syncing the file or its directory. It is for rows that a
    /// crash may lose, because the replay that derived them runs again and `holds` finds the file missing or short.
    /// A file that the crash tore is rejected on read, in the same way as a file that the host changed.
    /// Error cases:
    /// - the directory cannot be created
    /// - the lock file cannot be created or locked
    /// - a file cannot be written (`write_file`)
    /// - the old files cannot be pruned (`prune`)
    pub(crate) fn record_unsynced(&self, seq: u64, ts: Millis, rows: &DerivedOutput) -> anyhow::Result<()> {
        self.write(seq, ts, rows, false)
    }

    fn write(&self, seq: u64, ts: Millis, rows: &DerivedOutput, sync: bool) -> anyhow::Result<()> {
        fs::create_dir_all(&self.dir).with_context(|| format!("creating {}", self.dir.display()))?;
        // The history, a repair's rebuild and a replica each hold a store on this directory. A write's prune removes
        // partial files, so only one store writes at a time.
        let guard = File::create(self.dir.join(".lock")).with_context(|| format!("locking {}", self.dir.display()))?;
        guard.lock().with_context(|| format!("locking {}", self.dir.display()))?;
        self.write_file(seq, ts, &rows.financing, sync)?;
        self.write_file(seq, ts, &rows.binary_payouts, sync)?;
        // These syncs make the renames, and the directory's own entry, survive a crash once the history moves past
        // them.
        for dir in [Some(self.dir.as_path()), self.dir.parent()].into_iter().flatten().filter(|_| sync) {
            File::open(dir).and_then(|dir| dir.sync_all()).with_context(|| format!("syncing {}", dir.display()))?;
        }
        self.prune(ts.saturating_sub(self.retention_ms))
    }

    /// Writes `rows`, the command at `seq`'s rows of one kind, over any file of that kind for `seq`. Writes nothing
    /// when there are no rows.
    /// Error cases:
    /// - the partial file cannot be created, written or synced
    /// - the partial file cannot be renamed over the file
    fn write_file<T: Stored>(&self, seq: u64, ts: Millis, rows: &[T], sync: bool) -> anyhow::Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut bytes = Vec::with_capacity(HEADER + T::SIZE * rows.len());
        bytes.extend_from_slice(T::MAGIC);
        bytes.extend_from_slice(&ts.to_be_bytes());
        bytes.extend_from_slice(&(rows.len() as u64).to_be_bytes());
        for row in rows {
            row.put(&mut bytes);
        }
        let path = self.path::<T>(seq);
        let partial = path.with_extension(format!("{}.partial", T::EXTENSION));
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&partial)
            .with_context(|| format!("creating {}", partial.display()))?;
        let written = if sync { Paced::new(&mut file).write_all(&bytes) } else { file.write_all(&bytes) };
        written
            .and_then(|()| if sync { file.sync_all() } else { Ok(()) })
            .with_context(|| format!("writing {}", partial.display()))?;
        fs::rename(&partial, &path).with_context(|| format!("replacing {}", path.display()))
    }

    /// Returns whether the store holds `rows` for the command at `seq` timestamped `ts`, exactly as `record` would
    /// write them. A missing, damaged or different file does not count as holding them.
    pub(crate) fn holds(&self, seq: u64, ts: Millis, rows: &DerivedOutput) -> bool {
        let counts = (rows.financing.len(), rows.binary_payouts.len());
        self.rows(seq, ts, counts).is_ok_and(|found| found.is_some_and(|found| found == *rows))
    }

    /// Returns the rows of `command`, which the log holds, from this store when its files give the roots that
    /// `command` logs. Returns `None` when the command logs no rows or a file is missing.
    /// Error cases:
    /// - a count in `command`'s events does not fit this machine's words
    /// - a file cannot be read
    /// - the file's rows are not the ones `command`'s events cover
    pub(crate) fn derived(&self, command: &CommandEntry) -> anyhow::Result<Option<Derived>> {
        let (seq, events) = (command.sequenced.seq, command.events.as_deref().unwrap_or_default());
        let expected = covered(events)?;
        if expected == (0, 0) {
            return Ok(None);
        }
        let Some(rows) = self.rows(seq, command.sequenced.ts, expected)? else { return Ok(None) };
        Derived::checked(seq, events, rows)
    }

    /// Returns the rows of the command at `seq`, which the log in `dir` holds durably, in the same way as `derived`
    /// finds them. One read at a time reads the log and a file. The last rows found are stored for the next read. A
    /// read of the seq whose rows were last found returns those rows without looking at the files. A read that finds
    /// no file, or that fails, leaves the stored rows as they were. Any other read returns `None` when the store holds
    /// no file for the command, or in the cases where `derived` does.
    /// Error cases:
    /// - the log cannot be read at `seq`
    /// - as for `derived`
    pub(crate) fn derived_at(
        &self,
        dir: &Path,
        manifest: watch::Receiver<Manifest>,
        seq: u64,
    ) -> anyhow::Result<Option<Derived>> {
        let mut checked = self.checked.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, derived)) = checked.as_ref().filter(|(at, _)| *at == seq) {
            return Ok(Some(derived.clone()));
        }
        // Most commands have no file, and a command with no file costs no read of the log.
        let exists = |path: PathBuf| path.try_exists().with_context(|| format!("looking for {}", path.display()));
        if !exists(self.path::<FinancingRow>(seq))? && !exists(self.path::<BinaryPayoutRow>(seq))? {
            return Ok(None);
        }
        let context = || format!("reading the log at seq {seq} for its rows file");
        // Rows are vouched for only against a command that this node's start verified.
        manifest.borrow().ensure_served(Offset::start_of(seq)).with_context(context)?;
        let mut reader = LogReader::open(dir, Offset::start_of(seq), manifest).with_context(context)?;
        while let Some((_, entry)) = reader.next_entry().with_context(context)? {
            let LogEntry::Command(command) = entry else { continue };
            ensure!(command.sequenced.seq == seq, "the log reads seq {} at {seq}", command.sequenced.seq);
            let derived = self.derived(&command)?;
            if let Some(derived) = &derived {
                *checked = Some((seq, derived.clone()));
            }
            return Ok(derived);
        }
        Ok(None)
    }

    /// Returns the rows stored for the command at `seq` timestamped `ts`, as the host left them. `expected` gives the
    /// number of rows of each kind. Returns `None` when a file is missing.
    /// Error cases:
    /// - a file cannot be read
    /// - a file does not hold its expected count of that command's rows
    fn rows(
        &self,
        seq: u64,
        ts: Millis,
        (financing, payouts): (usize, usize),
    ) -> anyhow::Result<Option<DerivedOutput>> {
        let Some(financing) = self.read_file(seq, ts, financing)? else { return Ok(None) };
        let Some(binary_payouts) = self.read_file(seq, ts, payouts)? else { return Ok(None) };
        Ok(Some(DerivedOutput { financing, binary_payouts }))
    }

    /// Returns the `expected` rows of one kind stored for the command at `seq` timestamped `ts`. Returns `None` when
    /// there is no file. Reads nothing when no rows are expected.
    /// Error cases:
    /// - the file cannot be read
    /// - the file does not hold `expected` rows of that command
    fn read_file<T: Stored>(&self, seq: u64, ts: Millis, expected: usize) -> anyhow::Result<Option<Vec<T>>> {
        if expected == 0 {
            return Ok(Some(Vec::new()));
        }
        let path = self.path::<T>(seq);
        let mut file = match File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("opening {}", path.display())),
        };
        let len = HEADER + T::SIZE * expected;
        // The file's size must match the logged count before a byte is read, so a file that the host wrote cannot set
        // the size of the read.
        let size = file.metadata().with_context(|| format!("reading the size of {}", path.display()))?.len();
        ensure!(size == len as u64, "{} is not {expected} rows long", path.display());
        let mut bytes = vec![0; len];
        file.read_exact(&mut bytes).with_context(|| format!("reading {}", path.display()))?;
        ensure!(&bytes[..8] == T::MAGIC, "{} is not a rows file", path.display());
        ensure!(bytes[8..16] == ts.to_be_bytes(), "{} holds another command's rows", path.display());
        ensure!(bytes[16..HEADER] == (expected as u64).to_be_bytes(), "{} counts other rows", path.display());
        Ok(Some(bytes[HEADER..].chunks_exact(T::SIZE).map(T::take).collect()))
    }

    fn path<T: Stored>(&self, seq: u64) -> PathBuf {
        self.dir.join(format!("{seq}.{}", T::EXTENSION))
    }

    /// Removes these files from the store's directory:
    ///
    /// - a partial file;
    /// - a rows or payouts file whose first 16 bytes cannot be read;
    /// - a rows or payouts file whose magic is not its kind's;
    /// - a rows or payouts file whose timestamp is before `oldest`.
    ///
    /// For a rows or payouts file, `prune` reads only the first 16 bytes, which hold the magic and the timestamp.
    ///
    /// Error cases:
    /// - the directory cannot be listed
    /// - a directory entry cannot be read
    /// - a file cannot be removed
    fn prune(&self, oldest: Millis) -> anyhow::Result<()> {
        for entry in fs::read_dir(&self.dir).with_context(|| format!("listing {}", self.dir.display()))? {
            let path = entry?.path();
            let magic = match path.extension().and_then(|extension| extension.to_str()) {
                Some("partial") => None,
                Some(FinancingRow::EXTENSION) => Some(FinancingRow::MAGIC),
                Some(BinaryPayoutRow::EXTENSION) => Some(BinaryPayoutRow::MAGIC),
                _ => continue,
            };
            let stale = magic.is_none_or(|magic| {
                let mut header = [0; 16];
                let read = File::open(&path).and_then(|mut file| file.read_exact(&mut header));
                let stamp = read.ok().filter(|()| &header[..8] == magic);
                stamp.is_none_or(|()| Millis::from_be_bytes(header[8..].try_into().expect("8 bytes")) < oldest)
            });
            if stale {
                fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
            }
        }
        Ok(())
    }
}
