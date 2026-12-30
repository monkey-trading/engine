//! Each command's derived rows on disk, for the history's retention, so the financing and payout reads prove a
//! row the history lists once the rows have left memory (`DerivedRows`). The history writes a command's rows
//! as it takes them, and a rotation member's replica writes them as it follows, leaving a file that already
//! holds a command's rows, so the index finds them at its turn. One file a command for each kind of row it
//! derived, `<seq>.rows` for its financing and `<seq>.payouts` for its settlements' payouts: its stamp, its row
//! count and its rows. The host holds the files, so a reader takes a file's rows only once they give the roots
//! the log holds for the command (`Derived::checked`). The files sit in `<history.dir>/financing/`, about 18 MB a
//! rollover at 440k positions and 5.6 MB a settlement at 100k holders. A rebuild of an authenticated history
//! generation writes the rows of its own replay (`keep`), which rewrites a damaged file.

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

/// The directory under the history's own.
const DIR: &str = "financing";
/// A file's magic, the command's stamp and the row count.
const HEADER: usize = 24;

/// A kind of derived row, stored one file of them a command.
trait Stored: Sized {
    /// The file's extension and magic, and one row's bytes.
    const EXTENSION: &str;
    const MAGIC: &[u8; 8];
    const SIZE: usize;

    /// Appends the row's bytes.
    fn put(&self, bytes: &mut Vec<u8>);

    /// The row whose bytes are `bytes`, `SIZE` of them.
    fn take(bytes: &[u8]) -> Self;
}

impl Stored for FinancingRow {
    const EXTENSION: &str = "rows";
    const MAGIC: &[u8; 8] = b"engrows1";
    /// An account's 20 bytes, its market's 4 and the amount's 16, big-endian.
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
    /// An account's 20 bytes, its market's 4, the contracts' 16 and the payout's 16, big-endian.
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

/// The derived rows of the commands the history took, by seq, and the last ones a read checked
/// against the log.
pub(crate) struct RowsStore {
    dir: PathBuf,
    retention_ms: Millis,
    /// The directory of the node's daily snapshots, from which a derivation starts (`derive_through`).
    snapshots: Option<PathBuf>,
    checked: Mutex<Option<(u64, Derived)>>,
    /// One permit, held by the read that owns `derived_at`'s turn (`turn`).
    gate: Arc<Semaphore>,
}

impl RowsStore {
    /// The store under `history_dir`, keeping a command's rows `retention_ms` from its stamp, as the
    /// history keeps its rows.
    pub(crate) fn new(history_dir: &Path, retention_ms: Millis) -> Self {
        let (dir, gate) = (history_dir.join(DIR), Arc::new(Semaphore::new(1)));
        Self { dir, retention_ms, snapshots: None, checked: Mutex::default(), gate }
    }

    /// This store, its derivations starting from the daily snapshots in `dir`, when given.
    pub(crate) fn with_snapshots(self, dir: Option<PathBuf>) -> Self {
        Self { snapshots: dir, ..self }
    }

    /// The directory of the node's daily snapshots, if derivations start from them.
    pub(crate) fn snapshots(&self) -> Option<&Path> {
        self.snapshots.as_deref()
    }

    /// Waits for the turn to read from this store, which `derived_at` takes one at a time. A reader holds
    /// it from before it takes any permit the log's other readers share, so those waiting hold none.
    pub(crate) async fn turn(&self) -> OwnedSemaphorePermit {
        self.gate.clone().acquire_owned().await.expect("the store's gate is never closed")
    }

    /// Writes `rows`, the derived rows of the command at `seq` stamped `ts`, over any file for `seq`,
    /// and removes the files of commands stamped more than the retention before it.
    /// Error cases:
    /// - the directory or the file cannot be written, or an old file cannot be removed
    pub(crate) fn record(&self, seq: u64, ts: Millis, rows: &DerivedOutput) -> anyhow::Result<()> {
        self.write(seq, ts, rows, true)
    }

    /// Writes the rows a replay derived for the command at `seq` stamped `ts`, as the history's rebuilds
    /// and a replica's replay do, leaving a file that already holds them. A failure is a Warning and
    /// leaves the rows to the next replay.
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

    /// Applies the log in `dir` through the command at `through` to an engine of its own, checked against each
    /// command's logged events (`apply_logged`), and keeps each command's rows (`keep`), until `stop` is set: the
    /// rows a whole replay of the log would have left in the store, for a replica that applied only the commands
    /// after `through`. The store keeps a command's rows for its retention, so the engine starts at the newest
    /// daily snapshot stamped more than that before `through`'s command, or else at genesis, and reads only the
    /// log after it. How many commands' rows it kept, or none for a log that starts past genesis, which no empty
    /// engine applies, or a derivation `stop` ended.
    /// Error cases:
    /// - the log cannot be read, from where the engine starts included (`log::NotLocal` before the first segment
    ///   on this host), a command does not apply, or logs no events, or its logged events differ from the engine's
    /// - a command's rows are not those its events cover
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

    /// `derive_through`, its engine starting at the newest daily snapshot stamped more than the retention before
    /// `now`, the stamp of the log's newest command, rather than before `through`'s, when given: the rows of the
    /// commands before that are past the retention, and a copy the local window trimmed keeps the log from that
    /// snapshot on (`archive::window::Floors`), not from an earlier one.
    /// Error cases:
    /// - as `derive_through`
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
            // The rows are kept as a whole replay would leave them only from a log whose every command gives the
            // events it logged, as the engine, from a snapshot the host keeps, is checked by them alone.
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

    /// `record`, without syncing the file or its directory: for rows a crash may lose, because the replay
    /// that derived them runs again and `holds` finds the file missing or short. A file the crash tore is
    /// rejected on read, as the host's changes are.
    pub(crate) fn record_unsynced(&self, seq: u64, ts: Millis, rows: &DerivedOutput) -> anyhow::Result<()> {
        self.write(seq, ts, rows, false)
    }

    fn write(&self, seq: u64, ts: Millis, rows: &DerivedOutput, sync: bool) -> anyhow::Result<()> {
        fs::create_dir_all(&self.dir).with_context(|| format!("creating {}", self.dir.display()))?;
        // The history, a repair's rebuild and a replica each hold a store on this directory, and a write's
        // prune removes partial files, so one writes at a time.
        let guard = File::create(self.dir.join(".lock")).with_context(|| format!("locking {}", self.dir.display()))?;
        guard.lock().with_context(|| format!("locking {}", self.dir.display()))?;
        self.write_file(seq, ts, &rows.financing, sync)?;
        self.write_file(seq, ts, &rows.binary_payouts, sync)?;
        // The renames, and the directory's own entry, survive a crash once the history moves past them.
        for dir in [Some(self.dir.as_path()), self.dir.parent()].into_iter().flatten().filter(|_| sync) {
            File::open(dir).and_then(|dir| dir.sync_all()).with_context(|| format!("syncing {}", dir.display()))?;
        }
        self.prune(ts.saturating_sub(self.retention_ms))
    }

    /// Writes `rows`, one kind of the command at `seq`'s, over any file of that kind for `seq`; none when there are
    /// none.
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

    /// Whether the store holds `rows` for the command at `seq` stamped `ts`, as `record` would write them:
    /// files of those rows exactly. A missing, damaged or other file is not held.
    pub(crate) fn holds(&self, seq: u64, ts: Millis, rows: &DerivedOutput) -> bool {
        let counts = (rows.financing.len(), rows.binary_payouts.len());
        self.rows(seq, ts, counts).is_ok_and(|found| found.is_some_and(|found| found == *rows))
    }

    /// `command`'s rows, which the log holds, from this store when its files give the roots `command`
    /// logs; none when it logs none or a file is missing.
    /// Error cases:
    /// - a file cannot be read, or its rows are not the ones `command`'s events cover
    pub(crate) fn derived(&self, command: &CommandEntry) -> anyhow::Result<Option<Derived>> {
        let (seq, events) = (command.sequenced.seq, command.events.as_deref().unwrap_or_default());
        let expected = covered(events)?;
        if expected == (0, 0) {
            return Ok(None);
        }
        let Some(rows) = self.rows(seq, command.sequenced.ts, expected)? else { return Ok(None) };
        Derived::checked(seq, events, rows)
    }

    /// The rows of the command at `seq`, which the log in `dir` holds durably, as `derived` finds them.
    /// One read at a time reads the log and a file, and the last rows found are kept for the next.
    /// Error cases:
    /// - the log cannot be read at `seq`, or as for `derived`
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
        // A command with no file, as most are, costs no read of the log.
        let exists = |path: PathBuf| path.try_exists().with_context(|| format!("looking for {}", path.display()));
        if !exists(self.path::<FinancingRow>(seq))? && !exists(self.path::<BinaryPayoutRow>(seq))? {
            return Ok(None);
        }
        let context = || format!("reading the log at seq {seq} for its rows file");
        // Rows are vouched for only against a command this node's start verified.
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

    /// The rows stored for the command at `seq` stamped `ts`, `expected` of each kind, as the host left them; none
    /// when a file is missing.
    /// Error cases:
    /// - a file cannot be read, or is not a file of its count of rows of that command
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

    /// The `expected` rows of one kind stored for the command at `seq` stamped `ts`; none when there is no file,
    /// and no read when none are expected.
    /// Error cases:
    /// - the file cannot be read, or is not a file of `expected` rows of that command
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
        // Bounded by the logged count before a byte is read, so a host's file cannot size the read.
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

    /// Removes the files of commands stamped before `oldest`, files that hold no stamp, and the partial
    /// files a crash left.
    /// Error cases:
    /// - the directory cannot be listed, or a file cannot be read or removed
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
