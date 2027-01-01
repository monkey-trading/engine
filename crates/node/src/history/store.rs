//! This module stores the legacy history index, which is one SQLite file on disk.
//!
//! The file has two tables:
//!
//! - `events` holds each account event under its place in the log, `(seq, idx)`. Writing a command twice therefore
//!   rewrites the same rows.
//! - `progress` holds the last command indexed, its timestamp and the retention that the rows were pruned under. It
//!   is written in the same transaction as the events.
//!
//! The host can rewrite the file. Every connection therefore runs SQLite in defensive mode, with triggers and views
//! off. Every write and every read, inside its own transaction, rejects a schema that this code did not create.
//!
//! This module does not store the authenticated index. `authenticated` stores that, when snapshots are enabled.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, bail, ensure};
use engine_core::types::Millis;
use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags, OptionalExtension, ToSql, TransactionBehavior, params};
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::task::spawn_blocking;
use tracing::{debug, info, warn};

use crate::history::derived::{Deriver, Rows, indexed};
use crate::history::{HistoryEvent, Page, PageQuery, account_of};
use crate::log::{CommandEntry, Offset};
use crate::sequencer::{StreamBody, StreamMsg};

/// The version of the schema that this code writes, stored in the file's `user_version`. Schema 3 stores the last
/// command's timestamp in `progress`, so a page can read where its history begins without parsing the command.
const SCHEMA_VERSION: i64 = 3;
const SCHEMA: &str = "
    CREATE TABLE events (
        seq INTEGER NOT NULL,
        idx INTEGER NOT NULL,
        account BLOB NOT NULL,
        kind TEXT NOT NULL,
        ts INTEGER NOT NULL,
        event TEXT NOT NULL,
        PRIMARY KEY (seq, idx)
    ) WITHOUT ROWID;
    CREATE INDEX events_by_account ON events (account, seq, idx);
    CREATE INDEX events_by_account_kind ON events (account, kind, seq, idx);
    CREATE INDEX events_by_ts ON events (ts);
    CREATE TABLE progress (
        id INTEGER PRIMARY KEY CHECK (id = 0),
        command TEXT NOT NULL,
        ts INTEGER NOT NULL,
        retention_ms INTEGER NOT NULL
    );
";
/// The query for a page, newest first. `INDEXED BY` makes SQLite reject the query rather than plan a scan, so a
/// page reads at most `:limit` entries of the index.
const PAGE: &str = "SELECT seq, idx, ts, event FROM events INDEXED BY events_by_account
    WHERE account = :account AND (seq, idx) < (:before_seq, :before_idx) AND (seq, idx) > (:after_seq, :after_idx)
    ORDER BY seq DESC, idx DESC LIMIT :limit";
const PAGE_OF_KIND: &str = "SELECT seq, idx, ts, event FROM events INDEXED BY events_by_account_kind
    WHERE account = :account AND kind = :kind
        AND (seq, idx) < (:before_seq, :before_idx) AND (seq, idx) > (:after_seq, :after_idx)
    ORDER BY seq DESC, idx DESC LIMIT :limit";
/// The most commands written in one transaction, 1,024. It equals `QUEUE` in `mod.rs`, the commands that the feed
/// queues for the writer. One write can therefore receive all of a full queue. At the projected launch flow of 87
/// commands a second (`ops/runbooks/sev-snp-host.md`), a write receives the few commands that arrived since the last
/// one. This limit therefore applies only while the index catches up with the log. Each transaction also checks the
/// schema, writes the progress row and deletes the pruned events. A larger limit would spread that work over more
/// commands. It would also delay a stop, which the writer checks between writes.
const WRITE_BATCH: usize = 1024;
/// How long a connection waits for another connection's lock before it fails, 5 seconds. This is the wait that
/// rusqlite sets on every connection it opens. The code sets the wait itself so that a change in rusqlite does not
/// change it. With the write-ahead log, readers and the writer do not wait for each other. A wait therefore comes only
/// from rarer locks, such as the recovery of the write-ahead log after a crash. A page read that waits longer fails,
/// so its client gets an error instead of a request that hangs. The writer waits this long only while it opens the
/// index, and then retries in shorter waits (`WRITE_ATTEMPT`). Marks pages are read with this wait too.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// How long one attempt to start a write waits for the lock, 250 ms. This limits how long the writer takes to
/// notice a stop.
const WRITE_ATTEMPT: Duration = Duration::from_millis(250);
/// How long a write keeps retrying its start while another connection holds the write lock, 300 s. After that, the
/// write fails and the history owner stops.
const WRITE_WAIT: Duration = Duration::from_secs(300);
/// The most pages read at once, 16, each on its own connection. A read past it waits for a permit and does not fail.
/// No measurement sets this value. It limits the blocking threads and SQLite connections that page reads hold. At
/// SQLite's default page cache of about 2 MB a connection, it also limits their page caches to about 32 MB. A lower
/// value would queue more requests under load, and a higher one would let reads hold more threads and memory.
const MAX_READS: usize = 16;

/// Returns whether SQLite gave up waiting for a lock that another connection holds.
fn is_busy(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(e, _)
            if matches!(e.code, rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

/// One row of `sqlite_schema`: its type, name, table, and SQL.
pub(super) type SchemaRow = (String, String, String, Option<String>);

/// The one connection that writes to the index. It writes each command it receives into the index.
pub(super) struct Writer {
    conn: Connection,
    path: PathBuf,
    retention_ms: Millis,
    /// The schema that `SCHEMA` creates. Every write checks the file against it.
    schema: Vec<SchemaRow>,
    /// How long `write_derived` retries on a lock before it fails.
    write_wait: Duration,
    /// Whether the history has stopped. Setting it ends the wait for a lock.
    stop: Arc<AtomicBool>,
}

/// How far the index has progressed: the last command indexed, and the retention that its rows were pruned under.
pub(super) struct Progress {
    pub(super) command: CommandEntry,
    pub(super) retention_ms: Millis,
}

/// A reader of the index's pages. Each page is read on a new read-only connection.
#[derive(Clone)]
pub struct Reader {
    path: PathBuf,
    permits: Arc<Semaphore>,
    /// Whether the index has indexed every command that the log held when the node started.
    ready: watch::Receiver<bool>,
    /// The schema that `SCHEMA` creates. Every read checks the file against it.
    schema: Arc<[SchemaRow]>,
}

impl Writer {
    /// Opens the index at `path`, and returns it with its progress. The directory, the file and the schema are
    /// created if they are missing.
    ///
    /// One transaction checks the schema and the integrity of the whole file, then reads the progress. An event
    /// leaves the index once it is timestamped more than `retention_ms` before the newest command the index holds.
    /// Error cases:
    /// - the directory or the file cannot be created or opened
    /// - the file is not a SQLite database
    /// - the file cannot use a write-ahead log
    /// - SQLite rejects a setting
    /// - the transaction that checks the schema fails
    /// - the file holds another version of the schema
    /// - the file holds a schema that this code did not create
    /// - SQLite's integrity check finds the file damaged
    /// - the progress row cannot be read
    /// - the command the index holds does not parse
    /// - the progress row's timestamp is not the timestamp of the command it holds
    pub(super) fn open(path: &Path, retention_ms: Millis) -> anyhow::Result<(Self, Option<Progress>)> {
        Self::open_with(path, retention_ms, true)
    }

    /// Opens the index in the same way as `open`, but skips the integrity check when `integrity` is unset.
    ///
    /// Only `HistoryPlan::finish` unsets `integrity`, through `HistoryCheck::open_with`. It does so only for a plan
    /// that `HistoryPlan::for_member` built and whose read-only read succeeded. That read checked the file's integrity
    /// when the file existed. Nothing writes the file between that read and this call. When the read found no file,
    /// this call creates the file and does not check it.
    ///
    /// Error cases:
    /// - as for `open`, except for the integrity check
    pub(super) fn open_with(
        path: &Path,
        retention_ms: Millis,
        integrity: bool,
    ) -> anyhow::Result<(Self, Option<Progress>)> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let mut conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        harden(&conn)?;
        conn.busy_timeout(BUSY_TIMEOUT).context("setting the busy timeout")?;
        let mode: String = conn
            .pragma_update_and_check(None, "journal_mode", "wal", |row| row.get(0))
            .with_context(|| format!("opening {}", path.display()))?;
        ensure!(mode == "wal", "{} cannot use a write-ahead log, only {mode}", path.display());
        conn.pragma_update(None, "synchronous", "normal").context("setting synchronous")?;
        let schema = expected_schema();
        let tx = conn.transaction().context("starting the schema check")?;
        match tx.pragma_query_value(None, "user_version", |row| row.get(0)).context("reading the schema version")? {
            0 => {
                tx.execute_batch(SCHEMA).context("creating the history schema")?;
                tx.pragma_update(None, "user_version", SCHEMA_VERSION).context("setting the schema version")?;
            }
            SCHEMA_VERSION => {}
            other => bail!("{} holds history schema {other}, not {SCHEMA_VERSION}", path.display()),
        }
        check_schema(&tx, &schema, path)?;
        if integrity {
            check_integrity(&tx, path)?;
        }
        let row: Option<(String, Millis, Millis)> = tx
            .query_row("SELECT command, ts, retention_ms FROM progress WHERE id = 0", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .optional()
            .context("reading history progress")?;
        let progress = row
            .map(|(command, ts, retention_ms)| {
                let command: CommandEntry =
                    serde_json::from_str(&command).context("history progress: the last command taken")?;
                // A page reads where its history begins from `ts`, so `ts` must be the command's own timestamp.
                ensure!(ts == command.sequenced.ts, "history progress: its time is not the last command's");
                anyhow::Ok(Progress { command, retention_ms })
            })
            .transpose()?;
        tx.commit().context("committing the history schema")?;
        // Writes poll for the lock in short waits (`write_derived`), so the writer notices a stop within one wait.
        conn.busy_timeout(WRITE_ATTEMPT).context("setting the write attempt")?;
        Ok((
            Self { conn, path: path.to_owned(), retention_ms, schema, write_wait: WRITE_WAIT, stop: Arc::default() },
            progress,
        ))
    }

    /// Sets the total time to wait for a lock, and the flag that ends the wait, for tests.
    #[cfg(test)]
    pub(super) fn wait_for_locks(&mut self, total: Duration, stop: Arc<AtomicBool>) {
        self.write_wait = total;
        self.stop = stop;
    }

    /// Receives commands from `rx` until every sender is gone, with each command's derived rows from `deriver`.
    /// Whatever is queued is written in one transaction at a time. Sets `ready` once a command at or past
    /// `ready_at` is written. Also returns after a write when the history's stop flag is set. `run` reads that flag
    /// from `deriver`.
    /// Error cases:
    /// - a command's derived rows cannot be found (see `Deriver::rows`)
    /// - a write fails (see `write_derived`)
    pub(super) fn run(
        mut self,
        mut rx: mpsc::Receiver<Arc<StreamMsg>>,
        mut deriver: Deriver,
        ready: watch::Sender<bool>,
        ready_at: Option<u64>,
    ) -> anyhow::Result<()> {
        self.stop = deriver.stop_flag();
        let mut batch = Vec::new();
        while let Some(msg) = rx.blocking_recv() {
            batch.push(msg);
            while batch.len() < WRITE_BATCH
                && let Ok(msg) = rx.try_recv()
            {
                batch.push(msg);
            }
            let commands = batch
                .iter()
                .filter_map(|msg| match &msg.body {
                    StreamBody::Command(command) => Some(command),
                    _ => None,
                })
                .map(|command| Ok((command, deriver.rows(command)?)))
                .collect::<anyhow::Result<Vec<_>>>()?;
            let written = self.write_derived(&commands)?;
            if let (Some(at), Some(seq)) = (ready_at, written)
                && seq >= at
                && !ready.send_replace(true)
            {
                info!(seq, "history index caught up with the log");
            }
            if self.stop.load(Ordering::Acquire) {
                break;
            }
            batch.clear();
        }
        Ok(())
    }

    /// Writes the commands in `batch` in the same way as `write_derived`, for commands that derive no rows.
    /// Error cases:
    /// - as for `write_derived`
    #[cfg(test)]
    pub(super) fn write(&mut self, batch: &[Arc<StreamMsg>]) -> anyhow::Result<Option<u64>> {
        let commands: Vec<_> = batch
            .iter()
            .filter_map(|msg| match &msg.body {
                StreamBody::Command(command) => Some((command, None)),
                _ => None,
            })
            .collect();
        self.write_derived(&commands)
    }

    /// Writes `commands` in one transaction. The transaction holds the write lock from its start, and it first
    /// checks the schema. It then:
    ///
    /// - stores the account events of `commands`, with each command's derived rows after its logged events;
    /// - records the last command as indexed;
    /// - drops the events older than the retention allows.
    ///
    /// Returns the seq of the last command. Returns `None` in two cases:
    ///
    /// - `commands` is empty;
    /// - the history stops while the writer waits for the index's write lock.
    ///
    /// Error cases:
    /// - the file holds a schema this code did not create
    /// - the transaction fails
    /// - a seq is beyond SQLite's integer range
    /// - an event or command cannot be encoded
    pub(super) fn write_derived(&mut self, commands: &[(&CommandEntry, Option<Rows>)]) -> anyhow::Result<Option<u64>> {
        let Some((last, _)) = commands.last() else {
            return Ok(None);
        };
        let deadline = Instant::now() + self.write_wait;
        // Each attempt waits `WRITE_ATTEMPT` inside SQLite, and a held lock is retried until the deadline. A
        // stalled disk therefore does not end the writer for good.
        let mut last_warned: Option<Instant> = None;
        let tx = loop {
            match self.conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                Ok(tx) => break tx,
                Err(error) if is_busy(&error) && self.stop.load(Ordering::Acquire) => {
                    // The batch is left for the next start, which indexes it again from the log, in the same way as
                    // after a crash.
                    debug!("history stopped while waiting for the index's write lock");
                    return Ok(None);
                }
                Err(error) if is_busy(&error) && Instant::now() < deadline => {
                    if last_warned.is_none_or(|at: Instant| at.elapsed() >= Duration::from_secs(5)) {
                        warn!("the history index's write lock is held; retrying");
                        last_warned = Some(Instant::now());
                    }
                }
                Err(error) => return Err(error).context("starting a history write"),
            }
        };
        check_schema(&tx, &self.schema, &self.path)?;
        {
            let mut insert = tx
                .prepare("INSERT OR REPLACE INTO events (seq, idx, account, kind, ts, event) VALUES (?1, ?2, ?3, ?4, ?5, ?6)")
                .context("preparing the history insert")?;
            for (command, derived) in commands {
                let (seq, ts) = (i64::try_from(command.sequenced.seq).context("seq")?, command.sequenced.ts);
                for (idx, event) in indexed(command, derived.as_ref()).enumerate() {
                    let Some(account) = account_of(&event) else {
                        continue;
                    };
                    let json = serde_json::to_value(&*event).context("encoding an event")?;
                    let kind = json["type"].as_str().expect("events serialize with a type tag").to_owned();
                    let row = params![seq, idx as i64, &account.0[..], kind, ts, json.to_string()];
                    insert.execute(row).with_context(|| format!("storing event {seq}:{idx}"))?;
                }
            }
        }
        let taken = serde_json::to_string(last).context("encoding a command")?;
        tx.execute(
            "INSERT INTO progress (id, command, ts, retention_ms) VALUES (0, ?1, ?2, ?3)
             ON CONFLICT (id) DO UPDATE
             SET command = excluded.command, ts = excluded.ts, retention_ms = excluded.retention_ms",
            params![taken, last.sequenced.ts, self.retention_ms],
        )
        .context("storing history progress")?;
        let horizon = last.sequenced.ts.saturating_sub(self.retention_ms);
        tx.execute("DELETE FROM events WHERE ts < ?1", [horizon]).context("dropping events past retention")?;
        tx.commit().context("committing a history write")?;
        debug!(seq = last.sequenced.seq, commands = commands.len(), "history index took commands");
        Ok(Some(last.sequenced.seq))
    }
}

impl Reader {
    /// Returns a reader of the index at `path`, which the writer creates. The reader serves pages once `ready` is
    /// set.
    pub fn new(path: PathBuf, ready: watch::Receiver<bool>) -> Self {
        let schema = expected_schema().into();
        Self { path, permits: Arc::new(Semaphore::new(MAX_READS)), ready, schema }
    }

    /// Returns the page that `query` asks for, or `None` while the index is still indexing the commands that the log
    /// held when the node started.
    ///
    /// The page is read on a blocking thread that holds one of `MAX_READS` permits. The thread holds the permit
    /// until the read ends, even if the request is dropped.
    /// Error cases:
    /// - the index cannot be opened or read
    /// - the index holds a schema that this code did not create
    /// - the page limit does not fit SQLite's integer type
    /// - the index holds a row that does not parse
    /// - the read's task panics
    pub async fn page(&self, query: PageQuery) -> anyhow::Result<Option<Page>> {
        if !*self.ready.borrow() {
            return Ok(None);
        }
        let permit = self.permits.clone().acquire_owned().await.expect("the read semaphore is never closed");
        let (path, schema) = (self.path.clone(), self.schema.clone());
        let read = spawn_blocking(move || {
            let _permit = permit;
            read_page(&path, &schema, &query)
        });
        read.await.context("history reader task")?.map(Some)
    }
}

/// Reads the page that `query` asks for from the index at `path`. The read first checks that the index holds
/// exactly `schema`.
/// Error cases:
/// - the index cannot be opened or read
/// - the index holds another schema
/// - the page limit does not fit SQLite's integer type
/// - the index holds a row that does not parse
fn read_page(path: &Path, schema: &[SchemaRow], query: &PageQuery) -> anyhow::Result<Page> {
    let mut conn = open_reader(path)?;
    // The schema check and the page read see one snapshot of the file.
    let conn = conn.transaction().context("starting a history read")?;
    check_schema(&conn, schema, path)?;
    // The index's history begins at the newest command's timestamp less the retention that its rows were pruned
    // under. This matches how `write_derived` prunes them.
    let retained_from_ms = conn
        .query_row("SELECT ts, retention_ms FROM progress WHERE id = 0", [], |row| {
            Ok((row.get::<_, Millis>(0)?, row.get::<_, Millis>(1)?))
        })
        .optional()
        .context("reading history progress")?
        .map(|(ts, retention_ms)| ts.saturating_sub(retention_ms));
    let account = &query.account.0[..];
    let (before_seq, before_idx) = bound(query.before, i64::MAX);
    let (after_seq, after_idx) = bound(query.after, -1);
    // The query asks for one more row than the page holds, to learn whether an older page follows.
    let limit = i64::try_from(query.limit).context("page limit")?.saturating_add(1);
    let mut args: Vec<(&str, &dyn ToSql)> = vec![
        (":account", &account),
        (":before_seq", &before_seq),
        (":before_idx", &before_idx),
        (":after_seq", &after_seq),
        (":after_idx", &after_idx),
        (":limit", &limit),
    ];
    let sql = match &query.kind {
        Some(kind) => {
            args.push((":kind", kind));
            PAGE_OF_KIND
        }
        None => PAGE,
    };
    let mut stmt = conn.prepare(sql).context("preparing a history page")?;
    let rows = stmt
        .query_map(args.as_slice(), |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get::<_, String>(3)?)))
        .context("reading a history page")?;
    let mut events = rows
        .map(|row| {
            let (seq, idx, ts, event): (i64, i64, Millis, String) = row.context("reading a history row")?;
            let row = || format!("history row {seq}:{idx}");
            let cursor =
                Offset { seq: u64::try_from(seq).with_context(row)?, index: u32::try_from(idx).with_context(row)? };
            let event = serde_json::from_str(&event).with_context(|| format!("history event {cursor}"))?;
            Ok(HistoryEvent { cursor, ts, event })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let next = if events.len() > query.limit {
        events.truncate(query.limit);
        events.last().map(|event| event.cursor)
    } else {
        None
    };
    Ok(Page { events, next, retained_from_ms })
}

/// Removes the index at `path`, then the write-ahead log and shared-memory files that SQLite writes beside it. The
/// order is safe, because once the database file is gone, SQLite discards a write-ahead log left without one.
/// Error cases:
/// - a file exists but cannot be removed
pub(super) fn discard(path: &Path) -> anyhow::Result<()> {
    for suffix in ["", "-wal", "-shm"] {
        let mut file = path.as_os_str().to_owned();
        file.push(suffix);
        if let Err(e) = fs::remove_file(&file)
            && e.kind() != ErrorKind::NotFound
        {
            return Err(e).with_context(|| format!("removing {}", Path::new(&file).display()));
        }
    }
    Ok(())
}

fn open_reader(path: &Path) -> anyhow::Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags).with_context(|| format!("opening {}", path.display()))?;
    harden(&conn)?;
    conn.busy_timeout(BUSY_TIMEOUT).context("setting the busy timeout")?;
    Ok(conn)
}

/// Returns a hardened read-only connection to the index at `path`.
/// Error cases:
/// - the file cannot be opened
/// - a protection cannot be set
pub(super) fn read_only(path: &Path) -> anyhow::Result<Connection> {
    open_reader(path)
}

/// Sets the protections that every connection to the host's file runs with. Defensive mode rejects SQL that could
/// corrupt the file. Triggers and views are disabled, so none that the host adds can run. This schema has no
/// triggers or views. The schema's SQL cannot call functions with side effects. Cell sizes are checked as pages are
/// read.
/// Error cases:
/// - SQLite rejects a setting
pub(super) fn harden(conn: &Connection) -> anyhow::Result<()> {
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true).context("enabling defensive mode")?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false).context("disabling triggers")?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_VIEW, false).context("disabling views")?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false).context("distrusting the schema")?;
    conn.pragma_update(None, "cell_size_check", true).context("enabling cell size checks")
}

/// Returns the schema that `SCHEMA` creates, as `sqlite_schema` lists it.
pub(super) fn expected_schema() -> Vec<SchemaRow> {
    let conn = Connection::open_in_memory().expect("SQLite opens an in-memory database");
    conn.execute_batch(SCHEMA).expect("the history schema builds");
    schema_of(&conn).expect("an in-memory schema reads")
}

/// Returns the schema of `conn`'s database, as `sqlite_schema` lists it.
/// Error cases:
/// - the schema cannot be read
pub(super) fn schema_of(conn: &Connection) -> anyhow::Result<Vec<SchemaRow>> {
    let mut stmt = conn
        .prepare("SELECT type, name, tbl_name, sql FROM sqlite_schema ORDER BY type, name")
        .context("reading the schema")?;
    let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)));
    rows.context("reading the schema")?.collect::<Result<_, _>>().context("reading the schema")
}

/// Checks that the database at `path` holds exactly the schema `expected`. No table, index, trigger or view that
/// the host added can then run.
/// Error cases:
/// - the schema cannot be read
/// - the schema differs from `expected`
pub(super) fn check_schema(conn: &Connection, expected: &[SchemaRow], path: &Path) -> anyhow::Result<()> {
    ensure!(schema_of(conn)? == expected, "{} holds a schema this code did not create", path.display());
    Ok(())
}

/// Returns `cursor` as the `(seq, idx)` pair that SQLite compares, or `(absent, absent)` when there is no cursor.
/// Every stored seq fits an `i64`, so a larger seq becomes `i64::MAX`, which acts as the same limit.
fn bound(cursor: Option<Offset>, absent: i64) -> (i64, i64) {
    cursor.map_or((absent, absent), |c| (i64::try_from(c.seq).unwrap_or(i64::MAX), i64::from(c.index)))
}

/// Rejects the index that `conn` reads from `path` when SQLite's integrity check finds it damaged. A torn page, or
/// an index that does not match its table, would fail a later write or serve another row. One bad entry is
/// enough to reject the file.
/// Error cases:
/// - the check cannot run
/// - the check finds the file damaged
pub(super) fn check_integrity(conn: &Connection, path: &Path) -> anyhow::Result<()> {
    let integrity: String =
        conn.query_row("PRAGMA integrity_check(1)", [], |row| row.get(0)).context("checking the history index")?;
    ensure!(integrity == "ok", "{} is damaged: {integrity}", path.display());
    Ok(())
}

#[cfg(test)]
mod tests;
