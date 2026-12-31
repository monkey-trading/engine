//! This module supplies `ingest_and_collection_at_scale` with its commands and its measurements.
//!
//! The commands come from the recorded log, read pass after pass. The figures for what each update wrote, and for
//! the file's free space and layout, come from a connection of the module's own to the store's file. The benchmark
//! takes its timings itself.

use std::fs;
use std::ops::AddAssign;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use engine_core::Fixed;
use engine_core::financing::FinancingRow;
use engine_core::types::{AccountId, Millis};
use rusqlite::{Connection, OpenFlags, params};

use crate::history::authenticated::Index;
use crate::history::derived::Rows;
use crate::log::{CommandEntry, LogEntry, SegmentedLog, Stop};

/// A recorded log read `count` times as one longer log. `commands` is the number of commands in one reading of the log.
/// `span` is the time in milliseconds from the log's first timestamp to one past its last. Pass `k` adds `k` times
/// `commands` to each seq, and `k` times `span` to each timestamp.
pub(super) struct Passes {
    log: PathBuf,
    pub count: u64,
    pub commands: u64,
    pub span: Millis,
}

/// A rollover's synthetic financing rows, one for each position. `Rollover::new` gives each row's account and
/// market.
pub(super) struct Rollover(Rows);

/// The time that one step or probe of `ingest_and_collection_at_scale` took, and the work it did.
#[derive(Default)]
pub(super) struct Step {
    pub commands: usize,
    pub updates: usize,
    pub indexing: f64,
    pub collection: f64,
    /// The longest single collection call, in seconds.
    pub longest_call: f64,
    /// The longest run of collection calls after one update, in seconds.
    pub longest_turn: f64,
    pub deleted: usize,
    pub reclaimed: u64,
    /// The retirement receipts still queued after the step's last collection call. It is 0 when the step made no
    /// collection.
    pub queued: u64,
    pub proofs: Vec<f64>,
    pub written: Writes,
    /// The time of each update that held a rollover's rows, in seconds.
    pub rollovers: Vec<f64>,
}

/// What a range of versions wrote. It counts the nodes and their stored bytes, including the path keys, and the
/// values and their bytes.
#[derive(Clone, Copy, Default)]
pub(super) struct Writes {
    nodes: u64,
    node_bytes: u64,
    values: u64,
    value_bytes: u64,
}

/// A read-only connection to the store's file, separate from the store's own connection. The benchmark queries the
/// store's file through it between the store's writes.
pub(super) struct Written {
    conn: Connection,
    namespace: [u8; 32],
}

impl Passes {
    /// Returns the log at `log`, to be read `count` times, or once when `count` is 0. A first reading of the log counts
    /// its commands and the span of their timestamps. Panics when the log cannot be read. Also panics when the log
    /// holds no command.
    pub fn of(log: &Path, count: u64) -> Self {
        let (mut commands, mut first, mut last) = (0u64, None, 0);
        SegmentedLog::open(log, |entry| {
            if let LogEntry::Command(command) = entry {
                commands += 1;
                first.get_or_insert(command.sequenced.ts);
                last = command.sequenced.ts;
            }
            Ok(())
        })
        .expect("the log reads");
        let span = last - first.expect("the log holds a command") + 1;
        Self { log: log.to_owned(), count: count.max(1), commands, span }
    }

    /// Calls `visit` on every command from seq `from` on, through all the passes, until `visit` returns the error
    /// `Stop`. Panics on any other error, from `visit` or from reading the log.
    pub fn read(&self, from: u64, mut visit: impl FnMut(CommandEntry) -> anyhow::Result<()>) {
        for pass in from / self.commands..self.count {
            let (seqs, times) = (pass * self.commands, i64::try_from(pass).expect("a pass") * self.span);
            let read = SegmentedLog::open(&self.log, |entry| {
                let LogEntry::Command(mut command) = entry else { return Ok(()) };
                command.sequenced.seq += seqs;
                command.sequenced.ts += times;
                if command.sequenced.seq < from { Ok(()) } else { visit(command) }
            });
            if let Err(error) = read {
                assert!(error.is::<Stop>(), "the log reads: {error:#}");
                return;
            }
        }
    }
}

impl Rollover {
    /// Returns `rows` synthetic rows. Row `n` belongs to account `n % 100_000`. Row `n`'s market is one more than the
    /// number of whole 100,000s in `n`.
    pub fn new(rows: usize) -> Self {
        let rows = (0..rows)
            .map(|n| {
                let mut account = [0xaa; 20];
                account[..4].copy_from_slice(&u32::try_from(n % 100_000).expect("an account").to_be_bytes());
                let market = u32::try_from(n / 100_000).expect("a market") + 1;
                FinancingRow { account: AccountId(account), market, amount: Fixed::from_int(-1) }
            })
            .collect::<Vec<_>>();
        Self(Arc::new(rows.into()))
    }

    /// Returns the rows, as one command's derived rows.
    pub fn rows(&self) -> Rows {
        self.0.clone()
    }
}

impl Step {
    /// Prints the step's figures under `label`, for `index` and its store at `path`, over `wall` seconds. Panics when
    /// the file's free-page count or page size cannot be read.
    pub fn print(&self, label: &str, index: &Index, path: &Path, written: &Written, wall: f64) {
        let per_command = |secs: f64| secs * 1e6 / self.commands as f64;
        let per = |n: u64| n as f64 / self.commands as f64;
        let proof_ms = self.proofs.iter().sum::<f64>() * 1e3 / self.proofs.len().max(1) as f64;
        let head = index.head();
        let held = head.queue_hi - head.queue_lo;
        let bytes = fs::metadata(path).map_or(0, |metadata| metadata.len());
        let free = written.free_bytes();
        println!(
            "HISTORY_SCALE {label} at={} store_mb={} commands={} commands_per_s={:.0} indexing_us_per_command={:.0} \
             collection_us_per_command={:.0} ms_per_update={:.1} deleted_rows={} reclaimed_pages={} \
             head_proof_ms={proof_ms:.2} queued_receipts={} nodes_per_command={:.1} node_bytes_per_command={:.0} \
             values_per_command={:.2} value_bytes_per_command={:.0} deleted_rows_per_command={:.1} \
             events_held={held} free_mb={} bytes_per_event_held={:.0} longest_collection_call_ms={:.0} \
             longest_collection_turn_ms={:.0} rollovers={} longest_rollover_update_ms={:.0}",
            head.last_seq().unwrap_or(0),
            bytes >> 20,
            self.commands,
            self.commands as f64 / wall,
            per_command(self.indexing),
            per_command(self.collection),
            self.indexing * 1e3 / self.updates.max(1) as f64,
            self.deleted,
            self.reclaimed,
            self.queued,
            per(self.written.nodes),
            per(self.written.node_bytes),
            per(self.written.values),
            per(self.written.value_bytes),
            self.deleted as f64 / self.commands as f64,
            free >> 20,
            bytes.saturating_sub(free) as f64 / held.max(1) as f64,
            self.longest_call * 1e3,
            self.longest_turn * 1e3,
            self.rollovers.len(),
            self.rollovers.iter().fold(0f64, |longest, secs| longest.max(*secs)) * 1e3,
        );
    }
}

impl AddAssign for Writes {
    /// Adds another range's writes.
    fn add_assign(&mut self, other: Self) {
        self.nodes += other.nodes;
        self.node_bytes += other.node_bytes;
        self.values += other.values;
        self.value_bytes += other.value_bytes;
    }
}

impl Written {
    /// Returns a read-only connection to the store at `path`, for the rows of `namespace`. Panics when the store
    /// cannot be opened.
    pub fn open(path: &Path, namespace: [u8; 32]) -> Self {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).expect("the store opens");
        Self { conn, namespace }
    }

    /// Returns what the versions after `after`, up to and including `upto`, wrote. When `after` is `None`, the count
    /// starts at the first version. When `upto` is `None`, nothing is counted. The function counts every node that
    /// those versions wrote. It counts a value only when a leaf node for the value's key was written at the same
    /// version as the value. Panics when a query fails.
    pub fn between(&self, after: Option<u64>, upto: Option<u64>) -> Writes {
        let (after, upto) = (after.map_or(-1, |v| v as i64), upto.map_or(-1, |v| v as i64));
        let (nodes, node_bytes) = self
            .conn
            .query_row(
                "SELECT count(*), coalesce(sum(length(data) + length(path)), 0) FROM nodes
                 WHERE space = (SELECT id FROM spaces WHERE namespace = ?1) AND version > ?2 AND version <= ?3",
                params![&self.namespace[..], after, upto],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .expect("the nodes written");
        let (values, value_bytes) = self
            .conn
            .query_row(
                "SELECT count(*), coalesce(sum(length(v.data)), 0) FROM nodes n JOIN value_rows v
                   ON v.space = n.space AND v.key = substr(n.data, 2, 32) AND v.version = n.version
                 WHERE n.space = (SELECT id FROM spaces WHERE namespace = ?1) AND n.version > ?2 AND n.version <= ?3
                   AND substr(n.data, 1, 1) = x'02'",
                params![&self.namespace[..], after, upto],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .expect("the values written");
        Writes {
            nodes: nodes as u64,
            node_bytes: node_bytes as u64,
            values: values as u64,
            value_bytes: value_bytes as u64,
        }
    }

    /// Returns the number of the file's bytes on its free list. Panics when the file's free-page count or page size
    /// cannot be read.
    pub fn free_bytes(&self) -> u64 {
        let pragma = |name: &str| self.conn.pragma_query_value(None, name, |row| row.get::<_, i64>(0)).expect(name);
        (pragma("freelist_count") * pragma("page_size")) as u64
    }

    /// Prints each table's and index's pages and bytes, then the values and nodes by kind. Panics when a query fails.
    pub fn breakdown(&self) {
        let mut tables = self
            .conn
            .prepare(
                "SELECT name, count(*), sum(ncell), sum(payload), sum(unused), sum(pgsize) FROM dbstat GROUP BY name",
            )
            .expect("dbstat");
        let rows = tables
            .query_map([], |row| {
                Ok(format!(
                    "HISTORY_SCALE_TABLE name={} pages={} cells={} payload_bytes={} unused_bytes={} bytes={}",
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?
                ))
            })
            .expect("dbstat rows");
        rows.for_each(|row| println!("{}", row.expect("a dbstat row")));
        // Each kind is recognised by its stored form:
        // - A header (`model::Stored`) or a chunk of an event is stored whole in its leaf after a 0 byte. A header is
        //   known by its fixed length. An event's first chunk, or the state, is known by its JSON's first field. A
        //   later chunk of a large event counts as `other_whole`, or as a header when its length matches one.
        // - A receipt (`Receipt::encode`) is known by the namespace it starts with.
        // - The collection queue is known by its JSON.
        let kinds = |sql: &str, label: &str, params: &[&dyn rusqlite::ToSql]| {
            let mut statement = self.conn.prepare(sql).expect(label);
            let rows = statement
                .query_map(params, |row| {
                    Ok(format!(
                        "{label} kind={} rows={} data_bytes={} key_bytes={}",
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?
                    ))
                })
                .expect(label);
            rows.for_each(|row| println!("{}", row.expect(label)));
        };
        kinds(
            r#"SELECT CASE
                 WHEN substr(data, 1, 1) = x'00' THEN CASE
                     WHEN length(data) = 25 THEN 'list'
                     WHEN length(data) = 54 THEN 'queue_item'
                     WHEN length(data) = 58 THEN 'rank'
                     WHEN CAST(substr(data, 2, 10) AS TEXT) = '{"format":' THEN 'state'
                     WHEN CAST(substr(data, 2, 8) AS TEXT) = '{"type":' THEN 'event'
                     ELSE 'other_whole' END
                 WHEN substr(data, 1, 32) = ?1 THEN 'receipt'
                 WHEN CAST(substr(data, 1, 6) AS TEXT) = '{"lo":' THEN 'collection_queue'
                 ELSE 'other' END AS kind, count(*), sum(length(data)), sum(length(key))
             FROM value_rows GROUP BY kind"#,
            "HISTORY_SCALE_VALUES",
            &[&&self.namespace[..]],
        );
        kinds(
            "SELECT CASE substr(data, 1, 1) WHEN x'01' THEN 'internal' WHEN x'02' THEN 'leaf' WHEN x'00' THEN 'null'
                 ELSE 'json' END AS kind, count(*), sum(length(data)), sum(length(path))
             FROM nodes GROUP BY kind",
            "HISTORY_SCALE_NODES",
            &[],
        );
    }
}
