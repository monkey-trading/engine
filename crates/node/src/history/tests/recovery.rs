//! These tests check the legacy index's startup checks against the log, its readiness to serve, and its failures.

use super::*;

#[test]
fn the_writer_refuses_another_schema_version() {
    let path = file(&index_dir("schema"));
    drop(Writer::open(&path, 1).unwrap().0);
    Connection::open(&path).unwrap().pragma_update(None, "user_version", 1).unwrap();
    let err = Writer::open(&path, 1).err().expect("refused");
    assert!(format!("{err:#}").contains("history schema 1, not 3"), "{err:#}");
}

#[test]
fn the_writer_refuses_a_progress_time_that_is_not_its_commands() {
    let path = file(&index_dir("progress-time"));
    let mut writer = Writer::open(&path, 1_000).unwrap().0;
    writer.write(&[command(1, 500, vec![Event::Deposited { account: A, amount: Fixed::from_int(1) }])]).unwrap();
    drop(writer);
    assert!(Writer::open(&path, 1_000).unwrap().1.is_some(), "the untouched index resumes");
    Connection::open(&path).unwrap().execute("UPDATE progress SET ts = ts + 1", []).unwrap();
    let err = Writer::open(&path, 1_000).err().expect("refused");
    assert!(format!("{err:#}").contains("its time is not the last command's"), "{err:#}");
}

/// Entries missing from a secondary index cannot make retained events disappear from successful pages. The index is
/// rebuilt instead.
#[tokio::test]
async fn history_rebuilds_when_a_secondary_index_omits_events() {
    for index_name in ["events_by_account", "events_by_account_kind", "events_by_ts"] {
        let (dir, index) = (scratch_dir("history-index-omission"), index_dir("index-omission"));
        indexed_log(&dir, &index, 1).await;
        let path = file(&index);
        omit_index_entries(&path, index_name);
        let conn = Connection::open(&path).unwrap();
        let cursor_integrity: String =
            conn.query_row("PRAGMA integrity_check(progress)", [], |row| row.get(0)).unwrap();
        assert_eq!(cursor_integrity, "ok");
        let retained: u32 =
            conn.query_row("SELECT count(event) FROM events NOT INDEXED", [], |row| row.get(0)).unwrap();
        assert!(retained > 0, "event data remains intact");
        drop(conn);
        let cfg = HistorySection { dir: index, retention: RETENTION, marks: None };
        let mut history = open_history(&cfg, &dir).unwrap();
        assert_eq!(history.resume_at(), Offset::start_of(0), "{index_name} must trigger rebuilding");
        history.catch_up_to(Some(last_command_seq(&dir)));
        let query = PageQuery { account: TRADER, kind: None, before: None, after: None, limit: 200 };
        assert!(history.reader().page(query).await.unwrap().is_none(), "rebuild is unavailable until caught up");
    }
}

/// A member's plan checks the index's integrity when the member opens its copy, and the member's start then skips
/// the check. An index damaged after the check still opens at the start. An index damaged before the check is
/// planned for its rebuild.
#[tokio::test]
async fn a_members_plan_checks_the_index_when_it_opens_and_its_start_does_not() {
    let (dir, index) = (scratch_dir("history-member-plan"), index_dir("member-plan"));
    indexed_log(&dir, &index, 1).await;
    let cfg = HistorySection { dir: index.clone(), retention: RETENTION, marks: None };
    let start = |mut plan: crate::history::preflight::HistoryPlan| {
        crate::log::SegmentedLog::open(&dir, |entry| {
            plan.observe(&entry);
            Ok(())
        })
        .unwrap();
        plan.finish().unwrap().resume_at()
    };
    let planned = crate::history::preflight::HistoryPlan::for_member(&cfg).unwrap();
    omit_index_entries(&file(&index), "events_by_account");
    assert_ne!(start(planned), Offset::start_of(0), "the start checked the index's integrity again");
    let planned = crate::history::preflight::HistoryPlan::for_member(&cfg).unwrap();
    assert_eq!(start(planned), Offset::start_of(0), "the member's plan missed the damage");
}

/// Zeroes the entries of the secondary index `index_name` in the history index at `path`. Only SQLite's integrity
/// check finds this damage.
fn omit_index_entries(path: &Path, index_name: &str) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
    let root: u32 =
        conn.query_row("SELECT rootpage FROM sqlite_schema WHERE name = ?1", [index_name], |row| row.get(0)).unwrap();
    let page_size: u32 = conn.pragma_query_value(None, "page_size", |row| row.get(0)).unwrap();
    drop(conn);
    let mut bytes = fs::read(path).unwrap();
    let page = ((root - 1) * page_size) as usize;
    assert_eq!(bytes[page], 10, "fixture index fits on a leaf page");
    bytes[page + 1..page + page_size as usize].fill(0);
    bytes[page + 5..page + 7].copy_from_slice(&(page_size as u16).to_be_bytes());
    fs::write(path, bytes).unwrap();
}

/// Pages wait until the index has committed every command that the log held when the index started. A rebuild over a
/// logged history, and a restart behind the log, answer `None` until then. A restart with nothing left to index
/// serves at once.
#[tokio::test]
async fn pages_wait_until_the_index_has_taken_the_log_it_started_on() {
    // Each case is (the case's name, the deposits indexed before the restart, the deposits logged while the index
    // is down, whether pages are served at once).
    for (case, indexed, while_down, at_once) in
        [("rebuild", None, 3, false), ("behind", Some(2), 3, false), ("caught-up", Some(2), 0, true)]
    {
        let (dir, index) = (scratch_dir(&format!("history-ready-{case}")), index_dir(&format!("ready-{case}")));
        let node = TestSequencer::start_legacy(&dir, 1024);
        match indexed {
            Some(deposits) => {
                let history = TestHistory::start(&node, &dir, &index).await.unwrap();
                for n in 0..deposits {
                    node.submit(deposit(1, &format!("dep-{n}"))).await;
                }
                node.stop().await;
                history.finish().await.unwrap();
            }
            None => {
                node.stop().await;
                drop(Writer::open(&file(&index), ms(RETENTION)).unwrap());
            }
        }
        let node = TestSequencer::start_legacy(&dir, 1024);
        for n in 0..while_down {
            node.submit(deposit(1, &format!("down-{n}"))).await;
        }
        let tip = node.next_seq().await.checked_sub(1);
        // The writer cannot commit while this lock is held, so the index cannot catch up.
        let lock = Connection::open(file(&index)).unwrap();
        lock.execute_batch("BEGIN IMMEDIATE").unwrap();
        let history = TestHistory::start_with_tip(&node, &dir, &index, tip).unwrap();
        let query = || PageQuery { account: TRADER, kind: None, before: None, after: None, limit: 200 };
        assert_eq!(history.reader.page(query()).await.unwrap().is_some(), at_once, "{case}");
        lock.execute_batch("ROLLBACK").unwrap();
        let reader = history.reader.clone();
        node.stop().await;
        history.finish().await.unwrap();
        let page = reader.page(query()).await.unwrap().expect("caught up");
        assert_eq!(page.events, logged_history(&dir, TRADER), "{case}");
    }
}

/// The writer lets readers in once it has written a command at or past the tip it was given, and never before.
/// Without a tip, the writer leaves the flag to `catch_up_to`.
#[test]
fn the_writer_lets_readers_in_once_it_writes_the_tip() {
    // Each case is (the tip, the commands written, whether readers are let in).
    for (tip, seqs, let_in) in
        [(Some(5), [3, 4], false), (Some(5), [4, 5], true), (Some(5), [6, 7], true), (None, [1, 2], false)]
    {
        let writer = Writer::open(&file(&index_dir("writer-ready")), ms(RETENTION)).unwrap().0;
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        seqs.iter().for_each(|seq| tx.try_send(command(*seq, 0, Vec::new())).unwrap());
        drop(tx);
        let (ready, readers) = watch::channel(false);
        writer.run(rx, Deriver::none(), ready, tip).unwrap();
        assert_eq!(*readers.borrow(), let_in, "tip {tip:?}, wrote {seqs:?}");
    }
}

/// `catch_up_to` lets readers in at once only when the index already holds the tip. It waits when the index does not
/// yet hold the tip.
#[tokio::test]
async fn readers_wait_for_a_tip_the_index_has_not_taken() {
    let (dir, index) = (scratch_dir("history-tip"), index_dir("tip"));
    indexed_log(&dir, &index, 1).await;
    let next = last_command_seq(&dir) + 1;
    let cfg = HistorySection { dir: index.clone(), retention: RETENTION, marks: None };
    // Each case is (the tip, whether readers are let in at once).
    for (tip, at_once) in [(Some(next - 1), true), (Some(next), false), (Some(next + 1), false)] {
        let mut history = open_history(&cfg, &dir).unwrap();
        assert_eq!(history.resume_at(), Offset::start_of(next));
        history.catch_up_to(tip);
        assert_eq!(history.is_ready(), at_once, "tip {tip:?}");
    }
    // A fresh index on an empty log has nothing to index.
    let mut fresh =
        HistoryCheck::open(&HistorySection { dir: index_dir("tip-fresh"), retention: RETENTION, marks: None })
            .unwrap()
            .finish()
            .unwrap();
    fresh.catch_up_to(None);
    assert!(fresh.is_ready());
}

/// An index reopened under another retention serves the same pages as a fresh index built under that retention.
/// This holds whether the retention grew, shrank or stayed the same.
#[tokio::test]
async fn a_reopened_index_serves_what_a_rebuild_under_its_retention_would() {
    let dir = scratch_dir("history-retention-log");
    deposit_log(&dir, 3);
    let built = Duration::from_millis(1_500);
    for (case, retention) in
        [("same", built), ("shorter", Duration::from_millis(500)), ("longer", Duration::from_secs(3))]
    {
        let index = index_dir(&format!("retention-{case}"));
        assert_eq!(index_to_end(&dir, &index, built).await, Offset::start_of(0));
        let resumed = index_to_end(&dir, &index, retention).await;
        assert_eq!(resumed, Offset::start_of(if retention == built { 3 } else { 0 }), "{case}");
        let fresh = index_dir(&format!("retention-{case}-fresh"));
        index_to_end(&dir, &fresh, retention).await;
        let served = every_page(&Reader::new(file(&index), ready()), A, None, 10).await;
        assert_eq!(served, every_page(&Reader::new(file(&fresh), ready()), A, None, 10).await, "{case}");
    }
}

/// A history failure carries its cause. The test covers three causes:
///
/// - an index directory that cannot be used;
/// - an index that the node must discard but cannot remove;
/// - a damaged log segment that the feed meets while catching up.
#[tokio::test]
async fn a_history_failure_names_its_cause() {
    let (dir, index) = (scratch_dir("history-causes"), index_dir("causes"));
    let occupied = scratch_dir("history-causes-file");
    File::create(&occupied).unwrap();
    let cfg = HistorySection { dir: occupied.join("history"), retention: RETENTION, marks: None };
    let err = HistoryCheck::open(&cfg).err().expect("no directory under a file");
    assert!(format!("{err:#}").contains("creating"), "{err:#}");

    // The index is ahead of its log, and the host replaced the index's write-ahead log with a directory.
    let (log, stuck) = (scratch_dir("history-causes-stuck-log"), index_dir("causes-stuck"));
    deposit_log(&log, 10);
    index_to_end(&log, &stuck, RETENTION).await;
    lose_log_tail(&log);
    fs::create_dir(stuck.join(format!("{INDEX_FILE}-wal"))).unwrap();
    let cfg = HistorySection { dir: stuck, retention: RETENTION, marks: None };
    let err = open_history(&cfg, &log).err().expect("the index cannot be discarded");
    assert!(format!("{err:#}").contains(&format!("removing {}", cfg.dir.join(INDEX_FILE).display())), "{err:#}");

    indexed_log(&dir, &index, 1).await;
    let trusted = published_manifest(&dir);
    let manifest = Manifest::load(&dir).unwrap();
    let first = &manifest.segments[0];
    OpenOptions::new().append(true).open(dir.join(&first.file)).unwrap().write_all(b"\n").unwrap();
    let fresh = HistorySection { dir: index_dir("causes-fresh"), retention: RETENTION, marks: None };
    let mut history = HistoryCheck::open(&fresh).unwrap().finish().unwrap();
    history.catch_up_to(None);
    let (live, subscriber) = broadcast::channel(1);
    drop(live);
    let backfills = Arc::new(Semaphore::new(MAX_BACKFILLS));
    let feed = Feed::new(subscriber, dir.clone(), trusted, backfills, Some(history.resume_at()));
    let err = timeout(Duration::from_secs(10), history.run(feed, Deriver::none()))
        .await
        .unwrap()
        .expect_err("the feed fails");
    assert!(format!("{err:#}").contains("does not match its listing"), "{err:#}");
}

/// An index that the host corrupted, or that SQLite cannot use, fails with its cause. The Warning states that cause
/// when the node discards the index. The test covers these causes:
///
/// - each kind of bad row that a read meets;
/// - a progress value that does not decode;
/// - a file that is not SQLite, or that is gone;
/// - a database that cannot use a write-ahead log.
#[tokio::test]
async fn an_unusable_index_fails_with_its_cause() {
    let (dir, built) = (scratch_dir("history-corrupt"), index_dir("corrupt"));
    indexed_log(&dir, &built, 1).await;
    let query = || PageQuery { account: TRADER, kind: None, before: None, after: None, limit: 10 };
    // Each case is (the case's name, what the host changes, whether a read or the open meets the change, the cause
    // that the error states).
    let cases = [
        ("an event that does not parse", "UPDATE events SET event = 'not json'", false, "history event"),
        ("an event time that is not a number", "UPDATE events SET ts = 'x'", false, "reading a history row"),
        ("a seq out of range", "UPDATE events SET seq = -1", false, "history row -1:0"),
        ("an index out of range", "UPDATE events SET seq = 5, idx = -1", false, "history row 5:-1"),
        ("a last command that does not parse", "UPDATE progress SET command = 'x'", true, "the last command taken"),
        (
            "a retention that is not a number",
            "UPDATE progress SET retention_ms = 'x'",
            true,
            "reading history progress",
        ),
    ];
    for (n, (case, change, at_open, cause)) in cases.into_iter().enumerate() {
        let index = index_dir(&format!("corrupt-{n}"));
        fs::create_dir_all(&index).unwrap();
        for file in fs::read_dir(&built).unwrap() {
            let file = file.unwrap();
            fs::copy(file.path(), index.join(file.file_name())).unwrap();
        }
        Connection::open(file(&index)).unwrap().execute_batch(change).unwrap();
        let err = if at_open {
            Writer::open(&file(&index), ms(RETENTION)).err().expect(case)
        } else {
            Reader::new(file(&index), ready()).page(query()).await.expect_err(case)
        };
        assert!(format!("{err:#}").contains(cause), "{case}: {err:#}");
    }

    let gone = file(&index_dir("corrupt-gone"));
    let err = Reader::new(gone, ready()).page(query()).await.expect_err("no index file");
    assert!(format!("{err:#}").contains("opening"), "{err:#}");

    let junk = file(&index_dir("corrupt-junk"));
    fs::create_dir_all(junk.parent().unwrap()).unwrap();
    fs::write(&junk, "not a SQLite database, but long enough for SQLite to read its header and say so").unwrap();
    let err = Writer::open(&junk, 1).err().expect("not a database");
    assert!(format!("{err:#}").contains("not a database"), "{err:#}");

    let err = Writer::open(Path::new(":memory:"), 1).err().expect("no write-ahead log");
    assert!(format!("{err:#}").contains("cannot use a write-ahead log"), "{err:#}");
}

#[tokio::test]
async fn a_failed_index_write_stops_the_history_task() {
    let (dir, index) = (scratch_dir("history-fail"), index_dir("fail"));
    let node = TestSequencer::start_legacy(&dir, 1024);
    let history = TestHistory::start(&node, &dir, &index).await.unwrap();
    Connection::open(file(&index)).unwrap().execute_batch("DROP TABLE events").unwrap();
    node.submit(deposit(1, "dep-1")).await;
    let err = history.finish().await.expect_err("the write fails");
    assert!(format!("{err:#}").contains("did not create"), "{err:#}");
}

#[test]
fn a_write_outlasts_a_lock_held_past_one_busy_wait() {
    let path = file(&index_dir("busy-retry"));
    let mut writer = Writer::open(&path, ms(RETENTION)).unwrap().0;
    writer.wait_for_locks(Duration::from_secs(30), Arc::default());
    let lock = Connection::open(&path).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    // The lock is held for many busy waits, so a writer that gave up after one wait would fail.
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        lock.execute_batch("ROLLBACK").unwrap();
    });
    assert_eq!(writer.write(&sample_log()).unwrap(), Some(13));
    release.join().unwrap();
}

#[test]
fn a_write_still_fails_once_a_lock_outlasts_its_whole_wait() {
    let path = file(&index_dir("busy-fails"));
    let mut writer = Writer::open(&path, ms(RETENTION)).unwrap().0;
    writer.wait_for_locks(Duration::from_millis(200), Arc::default());
    let lock = Connection::open(&path).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    let error = writer.write(&sample_log()).unwrap_err();
    assert!(transient(&error), "{error:#}");
}

#[test]
fn a_stop_ends_the_wait_for_a_held_lock_at_once() {
    let path = file(&index_dir("busy-stop"));
    let mut writer = Writer::open(&path, ms(RETENTION)).unwrap().0;
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    writer.wait_for_locks(Duration::from_secs(300), stop.clone());
    let lock = Connection::open(&path).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        stop.store(true, std::sync::atomic::Ordering::Release);
    });
    let started = std::time::Instant::now();
    assert_eq!(writer.write(&sample_log()).unwrap(), None, "nothing is written");
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    stopper.join().unwrap();
    lock.execute_batch("ROLLBACK").unwrap();
    drop(writer);
    assert!(Writer::open(&path, ms(RETENTION)).unwrap().1.is_none(), "the stopped write left the index as it was");
}
