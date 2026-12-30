//! These benchmarks measure how fast the authenticated index indexes a recorded log's commands. They are run by
//! hand.
//!
//! `ingest_rate_on_a_recorded_log` reads these variables:
//!
//! - `HISTORY_BENCH_LOG` is a log directory whose first command is seq 0.
//! - `HISTORY_BENCH_COMMANDS` is the largest number of its commands to index, 20,000 by default. When the log holds
//!   fewer commands, the benchmark indexes all of them. A value of 0 indexes the whole log when the log's first entry
//!   is a command. Otherwise, a value of 0 indexes nothing.
//! - `HISTORY_BENCH_BATCH` is the number of commands in each update, by default the history owner's
//!   `INDEX_BATCH`. A value of 0 panics.
//!
//! The benchmark collects retired versions after each update whose last seq is at least 1,024 past the seq at which
//! it last collected. Before its first collection, it counts from seq 0. It makes at most 32 calls a collection. The
//! history owner uses the same numbers outside tests. Its `CERTIFY_COMMANDS` is 1,024, and its `MAX_COLLECTION_TURNS`
//! is 32. With the default batches, a run of at least 1,536 commands first collects after 1,536 commands. A run of
//! 1,025 to 1,535 commands collects after its short last update instead, and a shorter run never collects.
//!
//! The benchmark does not follow the rest of the owner's schedule. For example, the owner differs from it in these
//! ways:
//!
//! - The owner checks whether collection is due once a turn, after it has indexed the turn's commands.
//! - After a start, the owner collects in the first turn that ends with a command in the index.
//! - In its next turn, the owner continues a collection that still progresses after 32 calls. The benchmark waits
//!   until another 1,024 commands are indexed.
//! - The owner collects again when its input ends.
//! - The owner tries to sign a head once 1,024 commands have been indexed since its last signed head. It also tries
//!   after a collection that moved the root.
//!
//! The benchmark counts every update as `HISTORY_BENCH_BATCH` commands, even a last update that holds fewer. It prints
//! the elapsed time and that count after each update that brings the count to at least 10,000 past the count at its
//! last print. Before the first print, the count at the last print is taken as 0. With the defaults and a log of at
//! least 20,000 commands, it prints after 10,240 commands. It prints again after the last update, with a count of
//! 20,480, although it indexed 20,000 commands. It prints the head's root at the end. Two builds with the same stage
//! and batch sizes must print the same root for one log, because those sizes set the store's versions and retirement
//! receipts.
//!
//! The benchmark derives no rows. It leaves out a rollover's financing rows, which the owner indexes beside the
//! rollover's events. A log that spans a rollover is therefore indexed faster here than by the owner.
//!
//! `ingest_and_collection_at_scale` measures indexing and collection against the index's size. It grows a store,
//! which a later run resumes when `HISTORY_SCALE_HEAD` is set.

use std::time::Instant;

use super::*;
use crate::history::derived::Taken;
use crate::history::runtime::INDEX_BATCH;
use crate::log::{LogEntry, SegmentedLog, Stop};

mod measure;
use measure::{Passes, Rollover, Step, Written};

#[test]
#[ignore = "a timing run on a recorded log, by hand"]
fn ingest_rate_on_a_recorded_log() {
    let log = std::env::var("HISTORY_BENCH_LOG").expect("HISTORY_BENCH_LOG names a log directory");
    let count = |name: &str, default: usize| std::env::var(name).map_or(default, |n| n.parse().expect("a count"));
    let (limit, batch) = (count("HISTORY_BENCH_COMMANDS", 20_000), count("HISTORY_BENCH_BATCH", INDEX_BATCH));
    let mut commands = Vec::new();
    let read = SegmentedLog::open(Path::new(&log), |entry| {
        if let LogEntry::Command(command) = entry {
            commands.push(Taken { command, derived: None });
        }
        if commands.len() == limit { Err(Stop.into()) } else { Ok(()) }
    });
    if let Err(error) = read {
        assert!(error.is::<Stop>(), "the log reads: {error:#}");
    }
    let events = commands.iter().flat_map(|taken| taken.command.events.iter().flatten());
    let events = events.filter(|event| account_of(event).is_some()).count();
    let retention = crate::test_support::dev_config().history.retention_ms().expect("a retention");
    let (mut index, path) = fixture("bench-ingest", retention);
    let (started, mut collected, mut reported) = (Instant::now(), 0, 0);
    for (n, taken) in commands.chunks(batch).enumerate() {
        index.ingest_taken(taken).expect("the index takes the batch");
        if (n + 1) * batch >= reported + 10_000 {
            reported = (n + 1) * batch;
            println!("HISTORY_BENCH_STEP commands={reported} s={:.1}", started.elapsed().as_secs_f64());
        }
        let indexed = index.head().last_seq().unwrap_or(0);
        if indexed >= collected + 1_024 {
            for _ in 0..32 {
                let start = index.head().root;
                let report = index.maintenance(crate::authenticated::COMPLETE_RECEIPT_BUDGET).expect("collection");
                if report.idle || index.head().root == start {
                    break;
                }
            }
            collected = indexed;
        }
    }
    let took = started.elapsed().as_secs_f64();
    let bytes = fs::metadata(&path).expect("the store").len();
    let root = index.head().root;
    println!(
        "HISTORY_BENCH commands={} account_events={events} batch={batch} s={took:.1} commands_per_s={:.0} \
         events_per_s={:.0} store_bytes={bytes} root_version={:?} root_hash={}",
        commands.len(),
        commands.len() as f64 / took,
        events as f64 / took,
        root.version,
        hex::encode(root.hash)
    );
}

/// Measures indexing and collection against the index's size, on a recorded log that `HISTORY_BENCH_LOG` specifies.
/// The benchmark is run by hand.
///
/// `HISTORY_SCALE_STORE` is the path of the store. `HISTORY_SCALE_HEAD`, when set, is the path of a file that holds a
/// head that this benchmark saved, or a history-head certificate. The benchmark then resumes the store at that head.
/// Otherwise, the benchmark creates a new store at `HISTORY_SCALE_STORE`. Creating the store fails when the file
/// already exists. The benchmark then grows the store from the log's command after the store's last seq. A new store
/// has no last seq, so the benchmark starts at the log's seq 0. The growth runs in two phases:
///
/// - It indexes in updates of `HISTORY_SCALE_GROW_BATCH` commands, by default `INDEX_BATCH`, and reports in steps. A
///   step ends after the first update that brings the step's commands to `HISTORY_SCALE_STEP` or more, 20,480 by
///   default. After each step, the benchmark checks whether the last seq has reached `HISTORY_SCALE_UNTIL`, 0 by
///   default. The check comes only after a whole step, so with the default the growth phase runs one step.
/// - It then runs one probe for each update size in `HISTORY_SCALE_BATCHES`, by default 8, 32, 128 and 512. An empty
///   list, or an empty item in it, panics. A probe indexes in updates of its size. It ends, and reports once, after the
///   first update that brings its commands to `HISTORY_SCALE_PROBE` or more, 10,240 by default.
///
/// An update size of 0 makes each command an update of its own.
///
/// The run stops, even inside a phase, once it has read every command of every pass over the log. It then indexes no
/// partial update. It prints nothing and saves no head for an unfinished step or probe, and it runs no remaining
/// probe. The `HISTORY_SCALE_PASSES` item below describes the passes.
///
/// In both phases, the benchmark collects retired versions after each update whose last seq is at least 1,024 past the
/// seq at which it last collected. Before its first collection, it counts from the first seq the run indexes. With the
/// default updates of 512 commands, its first collection therefore comes after 1,536 commands. Each collection makes up
/// to `HISTORY_SCALE_COLLECTION_CALLS` calls, 32 by default, which is the owner's number outside tests. A value of 0
/// makes no collection call, but the benchmark still times the head proof after each update at which a collection is
/// due.
///
/// These variables shape the run:
///
/// - `HISTORY_SCALE_PASSES`, 1 by default, is the number of passes in the combined log, counted from seq 0. A value of
///   0 gives one pass. Each pass's seqs and timestamps are moved past the previous pass's, so a short recording can
///   feed a long run. A resumed run starts at the pass that holds the store's next seq. It indexes nothing when that
///   pass is past the last one. Every run first reads the whole log once, to count its commands and the span of their
///   timestamps.
/// - `HISTORY_SCALE_RETENTION_MS` sets a new store's retention, by default the dev config's. An event expires once the
///   newest indexed timestamp is more than the retention past the event's. A value of 0 or less panics when the
///   benchmark creates a new store.
/// - `HISTORY_SCALE_CACHE_INTERVAL_MS`, 300,000 milliseconds by default, sets the windows in which the benchmark pins
///   the head. The pins stand in for those of a node's recovery caches, but their schedule is the benchmark's own. Each
///   window starts at a whole multiple of the interval, counted from timestamp 0. After each update, the benchmark pins
///   the head when the update's last timestamp falls in a later window than the newest pin's. The first update of the
///   run pins the head whatever its timestamp. A value of 0 panics at the second update, unless
///   `HISTORY_SCALE_CACHE_RETAIN` is 0.
/// - `HISTORY_SCALE_CACHE_RETAIN`, 2 by default, is how many of the newest pins the benchmark holds. Collection retires
///   only versions older than the oldest pin. A value of 0 pins nothing.
/// - `HISTORY_SCALE_FREE_SHARE` asks collection to keep one in that many of the file's pages free for later writes.
///   A value of 0 or less keeps no page in reserve. Each collection call reclaims a bounded number of pages, so free
///   pages can remain either way. Without the variable, the store's own share applies.
/// - `HISTORY_SCALE_ROLLOVER_ROWS`, 0 by default, is the number of financing rows to synthesise for a rollover,
///   because the log does not hold them. Row `n` belongs to account `n % 100_000` in market `n / 100_000 + 1`.
///   Fewer than 100,000 rows therefore belong to that many accounts, all in market 1.
/// - `HISTORY_SCALE_ROLLOVER_EVERY_MS`, a day by default, is the length of a rollover period, measured on the commands'
///   timestamps. Each period starts at a whole multiple of it, counted from timestamp 0, so a one-day period starts at
///   midnight UTC. A value of 0 panics at the first command. The first period that a run reads sets the baseline, so it
///   gets no rows. The rows go on the first command of each later period. Each step and each probe prints how many of
///   its updates held rollover rows, and the time of the longest of those updates.
///
/// After each step and each probe, the benchmark prints:
///
/// - the last seq indexed, the store's size in MiB, the step's commands and the commands a second;
/// - the time a command takes to index and to collect, in microseconds, and the time an update takes to index, in
///   milliseconds;
/// - the rows that collection deleted, the pages it reclaimed and the retirement receipts still queued;
/// - the mean time in milliseconds of the head proof that a capture's signed head needs;
/// - what the updates wrote for each command, as nodes and their bytes and as values and their bytes, and the rows
///   deleted for each command;
/// - the events the index holds, its free space in MiB, and its bytes for each event held;
/// - the longest collection call and the longest run of calls after one update, in milliseconds;
/// - the number of rollover updates and the longest of their times, in milliseconds.
///
/// A step or probe in which no collection was due prints 0 for these figures:
///
/// - the retirement receipts still queued;
/// - the head proof's time;
/// - the longest collection call;
/// - the longest run of calls after one update.
///
/// After each step and each probe, the benchmark also saves the head beside the store, at the store's path with its
/// extension replaced by `head.json`. When `HISTORY_SCALE_BREAKDOWN` is set, the benchmark prints at the end of the run
/// each table's and index's pages and bytes, and the values and nodes by kind.
#[test]
#[ignore = "indexing and collection against the index's size, by hand"]
fn ingest_and_collection_at_scale() {
    let log = PathBuf::from(std::env::var("HISTORY_BENCH_LOG").expect("HISTORY_BENCH_LOG names a log directory"));
    let path = PathBuf::from(std::env::var("HISTORY_SCALE_STORE").expect("HISTORY_SCALE_STORE names a store"));
    let count = |name: &str, default: usize| std::env::var(name).map_or(default, |n| n.parse().expect("a count"));
    let (until, step, probe) = (
        count("HISTORY_SCALE_UNTIL", 0) as u64,
        count("HISTORY_SCALE_STEP", 20_480),
        count("HISTORY_SCALE_PROBE", 10_240),
    );
    let calls = count("HISTORY_SCALE_COLLECTION_CALLS", 32);
    let batches: Vec<usize> = std::env::var("HISTORY_SCALE_BATCHES")
        .unwrap_or_else(|_| "8,32,128,512".into())
        .split(',')
        .map(|batch| batch.parse().expect("an update size"))
        .collect();
    let saved = path.with_extension("head.json");
    let retention = match std::env::var("HISTORY_SCALE_RETENTION_MS") {
        Ok(ms) => ms.parse().expect("a retention in milliseconds"),
        Err(_) => crate::test_support::dev_config().history.retention_ms().expect("a retention"),
    };
    let mut index = match std::env::var("HISTORY_SCALE_HEAD") {
        Ok(head) => resumed(&path, Path::new(&head)),
        Err(_) => Index::empty(Store::create(&path).expect("a new store"), NAMESPACE, retention).expect("an index"),
    };
    if let Ok(share) = std::env::var("HISTORY_SCALE_FREE_SHARE") {
        index.store.keep_free_pages(share.parse().expect("a share")).expect("the store keeps the share");
    }
    let passes = Passes::of(&log, count("HISTORY_SCALE_PASSES", 1) as u64);
    let from = index.head().last_seq().map_or(0, |seq| seq + 1);
    println!(
        "HISTORY_SCALE from={from} store_mb={} retention_ms={} log_commands={} log_span_ms={} passes={}",
        fs::metadata(&path).expect("the store").len() >> 20,
        index.head().retention_ms,
        passes.commands,
        passes.span,
        passes.count
    );
    let written = Written::open(&path, index.head().root.namespace);
    let (interval, retain) =
        (count("HISTORY_SCALE_CACHE_INTERVAL_MS", 300_000) as i64, count("HISTORY_SCALE_CACHE_RETAIN", 2));
    let mut caches: std::collections::VecDeque<(Millis, crate::authenticated::Lease)> = Default::default();
    let (mut collected, mut pending, mut probes) = (from, Vec::new(), batches.into_iter());
    let (mut probing, mut batch) = (false, count("HISTORY_SCALE_GROW_BATCH", INDEX_BATCH));
    let (rows, every) =
        (count("HISTORY_SCALE_ROLLOVER_ROWS", 0), count("HISTORY_SCALE_ROLLOVER_EVERY_MS", 86_400_000) as i64);
    let rollover = Rollover::new(rows);
    let (mut rolled, mut rolling) = (None, false);
    let (mut step_of, mut started) = (Step::default(), Instant::now());
    passes.read(from, |command| {
        let seq = command.sequenced.seq;
        let period = command.sequenced.ts.div_euclid(every);
        let derived = (rows > 0 && rolled.replace(period).is_some_and(|last| period > last)).then(|| rollover.rows());
        rolling |= derived.is_some();
        pending.push(Taken { command, derived });
        if pending.len() < batch {
            return Ok(());
        }
        let (at, before) = (Instant::now(), index.head().root.version);
        index.ingest_taken(&pending).expect("the index takes the update");
        (step_of.indexing, step_of.commands, step_of.updates) =
            (step_of.indexing + at.elapsed().as_secs_f64(), step_of.commands + pending.len(), step_of.updates + 1);
        if std::mem::take(&mut rolling) {
            step_of.rollovers.push(at.elapsed().as_secs_f64());
        }
        step_of.written += written.between(before, index.head().root.version);
        pending.clear();
        let ts = index.head().last_ts().unwrap_or(0);
        if retain > 0 && caches.back().is_none_or(|(at, _)| ts.div_euclid(interval) > at.div_euclid(interval)) {
            caches.push_back((ts, index.store.lease(&index.head().root).expect("the head pins")));
            if caches.len() > retain {
                caches.pop_front();
            }
        }
        if seq >= collected + 1_024 {
            let at = Instant::now();
            for _ in 0..calls {
                let (root, call) = (index.head().root, Instant::now());
                let report = index.maintenance(crate::authenticated::COMPLETE_RECEIPT_BUDGET).expect("collection");
                step_of.longest_call = step_of.longest_call.max(call.elapsed().as_secs_f64());
                (step_of.deleted, step_of.reclaimed, step_of.queued) =
                    (step_of.deleted + report.deleted, step_of.reclaimed + report.pages_reclaimed, report.queued);
                if report.idle || index.head().root == root {
                    break;
                }
            }
            step_of.collection += at.elapsed().as_secs_f64();
            step_of.longest_turn = step_of.longest_turn.max(at.elapsed().as_secs_f64());
            let at = Instant::now();
            Index::resume(index.store.clone(), index.head()).expect("the head proves");
            step_of.proofs.push(at.elapsed().as_secs_f64());
            collected = seq;
        }
        let label = if probing { format!("probe_batch_{batch}") } else { "grow".to_owned() };
        if step_of.commands < if probing { probe } else { step } {
            return Ok(());
        }
        step_of.print(&label, &index, &path, &written, started.elapsed().as_secs_f64());
        fs::write(&saved, serde_json::to_vec(&index.head()).expect("the head encodes")).expect("the head is saved");
        (step_of, started, probing) = (Step::default(), Instant::now(), probing || seq >= until);
        if probing {
            match probes.next() {
                Some(next) => batch = next,
                None => return Err(Stop.into()),
            }
        }
        Ok(())
    });
    if std::env::var("HISTORY_SCALE_BREAKDOWN").is_ok() {
        written.breakdown();
    }
}

/// Returns the index of the store at `path`, resumed at the head in the file `head`. The file holds a head this
/// benchmark saved, or a history-head certificate whose statement holds the head. The store's versions after that head
/// are discarded. Panics when any step fails: opening the store, enabling its writes, reading the head, discarding the
/// later versions or resuming at the head.
fn resumed(path: &Path, head: &Path) -> Index {
    let store = Store::open_existing(path).expect("the store");
    store.enable_writes().expect("the store takes writes");
    let text = fs::read_to_string(head).expect("the head");
    let value: serde_json::Value = serde_json::from_str(&text).expect("a head");
    let head: Head = match value.get("payload").and_then(|payload| payload.as_str()) {
        Some(payload) => {
            let statement: serde_json::Value = serde_json::from_str(payload).expect("a head statement");
            serde_json::from_value(statement["head"].clone()).expect("a head")
        }
        None => serde_json::from_value(value).expect("a head"),
    };
    store.discard_after(&head.root).expect("the later versions are discarded");
    Index::resume(store, head).expect("the head resumes")
}
