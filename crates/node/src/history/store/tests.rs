//! These tests check the legacy index's store: its schema checks, its integrity check, its retention and its reads.

use super::*;

use engine_core::Fixed;
use engine_core::command::{Command, Sequenced};
use engine_core::event::Event;
use engine_core::types::AccountId;

use crate::log::LogEntry;
use crate::test_support::{assert_a_dropped_read_keeps_its_permit, scratch_dir};

/// A schema that the host altered is rejected by the writer as it opens the file, and by a reader that opens it
/// later. No trigger, view or index that the host added therefore runs.
#[tokio::test]
async fn a_schema_this_code_did_not_create_is_refused_by_the_writer_and_every_read() {
    let alterations = [
        "CREATE TRIGGER wipe AFTER INSERT ON events BEGIN DELETE FROM events; END",
        "CREATE VIEW recent AS SELECT * FROM events",
        "CREATE INDEX extra ON events (kind)",
        "DROP INDEX events_by_ts",
    ];
    for (n, alteration) in alterations.into_iter().enumerate() {
        let path = scratch_dir(&format!("history-schema-{n}")).join("history.sqlite");
        let writer = Writer::open(&path, 1).unwrap().0;
        Connection::open(&path).unwrap().execute_batch(alteration).unwrap();
        let query = PageQuery { account: AccountId([1; 20]), kind: None, before: None, after: None, limit: 1 };
        let read = Reader::new(path.clone(), watch::channel(true).1).page(query).await;
        assert!(format!("{:#}", read.unwrap_err()).contains("did not create"), "{alteration}");
        drop(writer);
        let err = Writer::open(&path, 1).err().expect("refused");
        assert!(format!("{err:#}").contains("did not create"), "{alteration}: {err:#}");
    }
}

/// A schema that the host changes while the node runs stops the writer's next write, which then changes nothing.
/// The trigger that the host added never runs.
#[test]
fn a_schema_changed_while_the_writer_runs_stops_its_next_write() {
    let path = scratch_dir("history-schema-live").join("history.sqlite");
    let mut writer = Writer::open(&path, i64::MAX).unwrap().0;
    let deposit = |seq| {
        let events = vec![Event::Deposited { account: AccountId([1; 20]), amount: Fixed::from_int(1) }];
        let sequenced = Sequenced { seq, ts: 0, cmd: Command::Tick };
        Arc::new(StreamMsg::new(
            Offset::start_of(seq),
            LogEntry::Command(CommandEntry { seal: None, sequenced, events: Some(events) }),
        ))
    };
    writer.write(&[deposit(1)]).unwrap();
    let wipe = "CREATE TRIGGER wipe AFTER INSERT ON events BEGIN DELETE FROM events; END";
    Connection::open(&path).unwrap().execute_batch(wipe).unwrap();
    let err = writer.write(&[deposit(2)]).expect_err("refused");
    assert!(format!("{err:#}").contains("did not create"), "{err:#}");
    let taken: String = writer.conn.query_row("SELECT command FROM progress", [], |row| row.get(0)).unwrap();
    assert_eq!(serde_json::from_str::<CommandEntry>(&taken).unwrap().sequenced.seq, 1);
    let rows: i64 = writer.conn.query_row("SELECT count(*) FROM events", [], |row| row.get(0)).unwrap();
    assert_eq!(rows, 1, "the first write's event is still there");
}

#[test]
fn every_connection_to_the_index_runs_defensive_with_an_untrusted_schema() {
    let path = scratch_dir("history-defensive").join("history.sqlite");
    let writer = Writer::open(&path, 1).unwrap().0;
    let reader = open_reader(&path).unwrap();
    for (side, conn) in [("writer", &writer.conn), ("reader", &reader)] {
        assert!(conn.db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE).unwrap(), "{side}");
        assert!(!conn.db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER).unwrap(), "{side}");
        assert!(!conn.db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_VIEW).unwrap(), "{side}");
        assert!(!conn.db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA).unwrap(), "{side}");
        let checked: bool = conn.pragma_query_value(None, "cell_size_check", |row| row.get(0)).unwrap();
        assert!(checked, "{side}");
    }
    // Defensive mode rejects a rewrite of the schema, even with `writable_schema` on.
    let rewrite = "PRAGMA writable_schema = ON; UPDATE sqlite_schema SET sql = sql WHERE name = 'events'";
    assert!(writer.conn.execute_batch(rewrite).is_err());
}

#[tokio::test]
async fn a_dropped_page_request_keeps_its_permit_until_its_read_ends() {
    // Without a write-ahead log, a held write lock also stalls readers.
    let dir = scratch_dir("history-read-permit");
    fs::create_dir_all(&dir).unwrap();
    let lock = Connection::open(dir.join("history.sqlite")).unwrap();
    lock.execute_batch(SCHEMA).unwrap();
    lock.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let reader = Reader::new(dir.join("history.sqlite"), watch::channel(true).1);
    let query = PageQuery { account: AccountId([1; 20]), kind: None, before: None, after: None, limit: 1 };
    let release = || lock.execute_batch("ROLLBACK").unwrap();
    assert_a_dropped_read_keeps_its_permit(&reader.permits, reader.page(query), release).await;
}

#[test]
fn a_page_reads_its_account_index_in_order_without_sorting() {
    let path = scratch_dir("history-plan").join("history.sqlite");
    let writer = Writer::open(&path, 1).unwrap().0;
    for (sql, index) in [(PAGE, "events_by_account"), (PAGE_OF_KIND, "events_by_account_kind")] {
        let mut explain = writer.conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let mut rows = explain.raw_query();
        let mut plan: Vec<String> = Vec::new();
        while let Some(row) = rows.next().unwrap() {
            plan.push(row.get(3).unwrap());
        }
        // The plan is one search of the index, limited on both sides by the cursors, in the index's order.
        assert_eq!(plan.len(), 1, "{plan:?}");
        assert!(plan[0].starts_with(&format!("SEARCH events USING INDEX {index} (")), "{plan:?}");
        assert!(plan[0].contains("(seq,idx)>(?,?) AND (seq,idx)<(?,?)"), "{plan:?}");
    }
}

/// Measures the legacy index's size against its retention on a recorded log. The benchmark is run by hand, and it
/// reads these variables:
///
/// - `HISTORY_BENCH_LOG` is a log whose first command is seq 0. It is required.
/// - `HISTORY_LEGACY_PASSES`, 1 by default, is how many times the benchmark passes over the log to write its
///   commands to the index. Each pass's seqs and timestamps are moved past the last pass's.
/// - `HISTORY_LEGACY_STORE` is the path of a new index. It is required.
/// - `HISTORY_LEGACY_RETENTION_MS` is the index's retention, in milliseconds. It is required.
/// - `HISTORY_LEGACY_STEP` is 204,800 by default.
///
/// Before the passes, the benchmark reads the log once more, to count its commands and measure their time span.
///
/// The benchmark panics in these cases:
///
/// - a required variable is unset;
/// - a variable that holds a number does not parse as an integer;
/// - `HISTORY_LEGACY_STEP` is 0, once the first full batch is written;
/// - the log cannot be read, or holds no command;
/// - the index cannot be opened, written or read.
///
/// The benchmark writes the commands in full batches of `WRITE_BATCH`, the most that the writer writes in one
/// transaction. A batch can span two passes. The commands left in the last batch, which is not full, are never
/// written.
///
/// Each print gives the events the index holds, and the sizes of the index's file, its write-ahead log and its free
/// pages, in MiB. The write-ahead log's size is read from the index's path with its
/// extension replaced by `sqlite-wal`. It is printed as 0 when that file's metadata cannot be read. Each print also
/// gives the bytes in use for each event held. The benchmark derives no rollover rows.
#[test]
#[ignore = "the index's size on a recorded log, by hand"]
fn index_size_on_a_recorded_log() {
    use std::time::Instant;

    use crate::log::SegmentedLog;

    let log = PathBuf::from(std::env::var("HISTORY_BENCH_LOG").expect("HISTORY_BENCH_LOG names a log directory"));
    let path = PathBuf::from(std::env::var("HISTORY_LEGACY_STORE").expect("HISTORY_LEGACY_STORE names a new index"));
    let number = |name: &str| std::env::var(name).ok().map(|n| n.parse::<i64>().expect("a number"));
    let retention = number("HISTORY_LEGACY_RETENTION_MS").expect("HISTORY_LEGACY_RETENTION_MS");
    let (passes, step) =
        (number("HISTORY_LEGACY_PASSES").unwrap_or(1), number("HISTORY_LEGACY_STEP").unwrap_or(204_800));
    let (mut commands, mut first, mut last) = (0i64, None, 0);
    SegmentedLog::open(&log, |entry| {
        if let LogEntry::Command(command) = entry {
            commands += 1;
            first.get_or_insert(command.sequenced.ts);
            last = command.sequenced.ts;
        }
        Ok(())
    })
    .expect("the log reads");
    let span = last - first.expect("the log holds a command") + 1;
    let mut writer = Writer::open(&path, retention).expect("a new index").0;
    let (mut batch, mut taken, mut started) = (Vec::new(), 0i64, Instant::now());
    for pass in 0..passes {
        SegmentedLog::open(&log, |entry| {
            let LogEntry::Command(mut command) = entry else { return Ok(()) };
            command.sequenced.seq += u64::try_from(pass * commands).expect("a seq");
            command.sequenced.ts += pass * span;
            batch.push(Arc::new(StreamMsg::new(Offset::start_of(command.sequenced.seq), LogEntry::Command(command))));
            if batch.len() < WRITE_BATCH {
                return Ok(());
            }
            writer.write(&batch).expect("the index takes the batch");
            taken += batch.len() as i64;
            batch.clear();
            if taken % step < WRITE_BATCH as i64 {
                let conn = Connection::open(&path).expect("the index");
                let pragma = |name: &str| conn.pragma_query_value(None, name, |row| row.get::<_, i64>(0)).expect(name);
                let held: i64 = conn.query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0)).expect("events");
                let bytes = fs::metadata(&path).expect("the index").len() as i64;
                let wal = fs::metadata(path.with_extension("sqlite-wal")).map_or(0, |metadata| metadata.len());
                let free = pragma("freelist_count") * pragma("page_size");
                println!(
                    "HISTORY_LEGACY at={taken} commands_per_s={:.0} events_held={held} store_mb={} wal_mb={} free_mb={} \
                     bytes_per_event_held={:.0}",
                    step as f64 / started.elapsed().as_secs_f64(),
                    bytes >> 20,
                    wal >> 20,
                    free >> 20,
                    (bytes - free) as f64 / held.max(1) as f64
                );
                started = Instant::now();
            }
            Ok(())
        })
        .expect("the log reads");
    }
}
