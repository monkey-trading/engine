//! These tests check the marks cache on disk. They cover bucketing, per-resolution retention, seeding that never
//! overwrites log-derived rows, backfill markers, paging, and a rebuild of a file that the host altered.
//!
//! `chain.rs` tests the chained index over the rows. It checks what each row links to below it, and what each read
//! rejects when a link or a committed head does not match.

mod bench;
mod chain;
mod frozen;
mod prune;
mod refusals;
mod replay;

use std::path::PathBuf;

use engine_core::Fixed;
use rusqlite::Connection;

use super::{Coverage, MARKS_FILE, Seed, Store, expected_schema};
use crate::history::marks::{MarkEntry, MarksPage, Provenance, Resolution, Retentions};
use crate::history::store::{read_only, schema_of};
use crate::test_support::scratch_dir;

/// Returns the default test marks key, from which the shared store constructors derive their row tags.
fn mac_key() -> [u8; 32] {
    [0x42; 32]
}

/// Opens a store on a fresh scratch file.
fn fresh_store(name: &str, retentions: Retentions) -> Store {
    Store::open(&scratch_dir(name).join(MARKS_FILE), retentions, mac_key()).unwrap()
}

/// Opens a store on a fresh scratch file, and returns the file's path with the store.
fn fresh_store_at(name: &str, retentions: Retentions) -> (PathBuf, Store) {
    let path = scratch_dir(name).join(MARKS_FILE);
    (path.clone(), Store::open(&path, retentions, mac_key()).unwrap())
}

/// Returns a one-hour retention for every resolution except 1d, which stays unbounded.
fn hour_retentions() -> Retentions {
    Retentions { s1: 3_600_000, m1: 3_600_000, h1: 3_600_000, d1: None }
}

fn fixed(text: &str) -> Fixed {
    text.parse().unwrap()
}

/// Returns the whole 1m series of `market` as one page.
async fn minute(store: &Store, market: u32) -> MarksPage {
    store.reader().page(market, Resolution::M1, i64::MIN, i64::MAX, 10_000, 10_000).await.unwrap()
}

/// Builds a page entry for comparisons.
fn entry(ts: i64, open: &str, high: &str, low: &str, close: &str, provenance: Provenance) -> MarkEntry {
    MarkEntry { ts, open: fixed(open), high: fixed(high), low: fixed(low), close: fixed(close), provenance }
}

#[tokio::test]
async fn samples_merge_into_ohlc_buckets_at_every_resolution() {
    let mut store = fresh_store("marks-observe", Retentions::defaults());
    let market = 7;
    // Write three marks across two seconds, moving up and then down.
    store
        .observe(&[
            (market, 1_792_489_875_400, fixed("100")),
            (market, 1_792_489_875_700, fixed("110")),
            (market, 1_792_489_876_200, fixed("90")),
        ])
        .unwrap();
    // The marks fill two 1s buckets, the first from 100 to 110 and the second with 90 alone.
    let page = store.reader().page(market, Resolution::S1, i64::MIN, i64::MAX, 10, 10).await.unwrap();
    assert_eq!(
        page.entries,
        [
            entry(1_792_489_875_000, "100", "110", "100", "110", Provenance::LogDerived),
            entry(1_792_489_876_000, "90", "90", "90", "90", Provenance::LogDerived),
        ]
    );
    // The 1m bucket that the samples share covers the whole move, and the 1h and 1d buckets include it one level up.
    let page = minute(&store, market).await;
    assert_eq!(page.entries, [entry(1_792_489_860_000, "100", "110", "90", "90", Provenance::LogDerived)]);
    for resolution in [Resolution::H1, Resolution::D1] {
        let page = store.reader().page(market, resolution, i64::MIN, i64::MAX, 10, 10).await.unwrap();
        assert_eq!(page.entries.len(), 1, "{resolution:?}");
        assert_eq!(page.entries[0].high, fixed("110"), "{resolution:?}");
    }
    // Another market's rows stay separate.
    store.observe(&[(9, 1_792_489_875_500, fixed("1"))]).unwrap();
    let page = store.reader().page(9, Resolution::S1, i64::MIN, i64::MAX, 10, 10).await.unwrap();
    assert_eq!(page.entries.len(), 1);
}

#[tokio::test]
async fn an_unchanged_mark_keeps_the_bucket_close() {
    let mut store = fresh_store("marks-unchanged", Retentions::defaults());
    let market = 1;
    // The same mark twice within one 1s bucket moves neither the high nor the low, and the close is unchanged.
    store.observe(&[(market, 1_792_489_875_100, fixed("5")), (market, 1_792_489_875_500, fixed("5"))]).unwrap();
    let page = store.reader().page(market, Resolution::S1, i64::MIN, i64::MAX, 10, 10).await.unwrap();
    assert_eq!(page.entries, [entry(1_792_489_875_000, "5", "5", "5", "5", Provenance::LogDerived)]);
}

#[tokio::test]
async fn retention_prunes_each_resolution_by_its_own_window() {
    let mut store = fresh_store("marks-retention", hour_retentions());
    let market = 1;
    let base = 1_792_000_000_000_i64;
    // One sample lies an hour and a second before the newest. Every bounded resolution prunes it, and the 1d bucket
    // at its floor survives.
    store.observe(&[(market, base, fixed("1")), (market, base + 3_600_000 + 1_000, fixed("2"))]).unwrap();
    let older = base + 1_000;
    for resolution in [Resolution::S1, Resolution::M1, Resolution::H1] {
        let page = store.reader().page(market, resolution, i64::MIN, i64::MAX, 10, 10).await.unwrap();
        let kept: Vec<_> = page.entries.iter().map(|entry| entry.ts).collect();
        assert!(kept.iter().all(|&ts| ts > older), "{resolution:?} kept {kept:?}");
        assert_eq!(kept.len(), 1, "{resolution:?} keeps only the newest bucket");
    }
    let page = store.reader().page(market, Resolution::D1, i64::MIN, i64::MAX, 10, 10).await.unwrap();
    assert_eq!(page.entries.len(), 1, "1d is unbounded");
}

#[tokio::test]
async fn seeding_inserts_only_missing_buckets_and_never_overwrites_log_marks() {
    let mut store = fresh_store("marks-seed", Retentions::defaults());
    let market = 1;
    let base = 1_792_489_860_000;
    store.observe(&[(market, base + 10_000, fixed("100"))]).unwrap();
    // Seed a provider candle over the log-derived minute, and one for a minute that the log never saw.
    let inserted = store
        .seed(
            &[
                Seed {
                    market,
                    resolution: Resolution::M1,
                    ts: base,
                    open: fixed("1"),
                    high: fixed("2"),
                    low: fixed("0"),
                    close: fixed("1"),
                },
                Seed {
                    market,
                    resolution: Resolution::M1,
                    ts: base + 60_000,
                    open: fixed("3"),
                    high: fixed("4"),
                    low: fixed("2"),
                    close: fixed("3"),
                },
            ],
            base + 60_000,
        )
        .unwrap();
    assert_eq!(inserted, 1, "the log-derived bucket is kept, the new one inserted");
    let page = minute(&store, market).await;
    assert_eq!(page.entries.len(), 2);
    // The log-derived bucket is untouched. It still holds the log mark, and it is still log-derived.
    assert_eq!(page.entries[0], entry(base, "100", "100", "100", "100", Provenance::LogDerived));
    assert_eq!(page.entries[1], entry(base + 60_000, "3", "4", "2", "3", Provenance::SeededFromProvider));
    // A live sample after the seed replaces the seeded bucket. A log-derived bucket holds exactly what the log
    // proves, and no provider values under a log-derived label.
    store.observe(&[(market, base + 60_000 + 1_000, fixed("3"))]).unwrap();
    let page = minute(&store, market).await;
    assert_eq!(page.entries[1], entry(base + 60_000, "3", "3", "3", "3", Provenance::LogDerived));
}

#[tokio::test]
async fn a_second_log_sample_merges_into_the_log_derived_bucket() {
    let mut store = fresh_store("marks-second-sample", Retentions::defaults());
    let market = 1;
    let base = 1_792_489_860_000;
    // Seed a provider minute, then write two log marks inside it. The first mark replaces the seed, and the second
    // merges into the bucket, which is log-derived by then.
    store
        .seed(
            &[Seed {
                market,
                resolution: Resolution::M1,
                ts: base,
                open: fixed("1"),
                high: fixed("9"),
                low: fixed("0"),
                close: fixed("5"),
            }],
            base,
        )
        .unwrap();
    store.observe(&[(market, base + 10_000, fixed("3"))]).unwrap();
    store.observe(&[(market, base + 40_000, fixed("4"))]).unwrap();
    let page = minute(&store, market).await;
    assert_eq!(page.entries, [entry(base, "3", "4", "3", "4", Provenance::LogDerived)]);
}

#[tokio::test]
async fn reset_log_derived_drops_only_what_the_log_proves() {
    let mut store = fresh_store("marks-reset", Retentions::defaults());
    let market = 1;
    let base = 1_792_489_860_000;
    store.observe(&[(market, base + 10_000, fixed("3"))]).unwrap();
    store
        .seed(
            &[Seed {
                market,
                resolution: Resolution::M1,
                ts: base + 60_000,
                open: fixed("1"),
                high: fixed("2"),
                low: fixed("0"),
                close: fixed("1"),
            }],
            base + 60_000,
        )
        .unwrap();
    store.reset_log_derived().unwrap();
    let page = minute(&store, market).await;
    assert_eq!(page.entries.len(), 1, "{page:?}");
    assert_eq!(page.entries[0].ts, base + 60_000);
    assert_eq!(page.entries[0].provenance, Provenance::SeededFromProvider);
}

#[tokio::test]
async fn a_backfilled_marker_records_its_depths_and_survives_a_reopen() {
    let (path, mut store) = fresh_store_at("marks-markers", Retentions::defaults());
    let coverage =
        Coverage { depths: (86_400_000, 86_400_000, 86_400_000), retentions: (3_600_000, 3_600_000, 3_600_000, None) };
    store.mark_backfilled(3, "coinbase", "BTC-USD", 1_792_000_000_000, coverage).unwrap();
    assert_eq!(store.backfilled().unwrap(), [(3, coverage)].into_iter().collect());
    drop(store);
    let store = Store::open(&path, Retentions::defaults(), mac_key()).unwrap();
    assert_eq!(store.backfilled().unwrap(), [(3, coverage)].into_iter().collect());
}

#[tokio::test]
async fn pages_are_oldest_first_capped_with_a_next_cursor() {
    let (path, mut store) = fresh_store_at("marks-pages", Retentions::defaults());
    let market = 1;
    let base = 1_792_489_860_000;
    for n in 0_i64..5 {
        store.observe(&[(market, base + n * 60_000, Fixed::from_int(n))]).unwrap();
    }
    drop(store);
    let reader = Store::open(&path, Retentions::defaults(), mac_key()).unwrap().reader();
    // A window larger than the cap pages by following `next` as `from_ms`.
    let mut from = i64::MIN;
    let mut seen = Vec::new();
    loop {
        let page = reader.page(market, Resolution::M1, from, i64::MAX, 2, 2).await.unwrap();
        assert!(page.entries.len() <= 2, "{page:?}");
        assert_eq!(page.max_limit, 2);
        seen.extend(page.entries.iter().map(|entry| entry.ts));
        match page.next {
            Some(next) => from = next,
            None => break,
        }
    }
    assert_eq!(seen, (0..5).map(|n| base + n * 60_000).collect::<Vec<_>>());
    // `to_ms` is the window's inclusive upper limit.
    let page = reader.page(market, Resolution::M1, base + 60_000, base + 3 * 60_000, 10, 10).await.unwrap();
    assert_eq!(
        page.entries.iter().map(|entry| entry.ts).collect::<Vec<_>>(),
        vec![base + 60_000, base + 2 * 60_000, base + 3 * 60_000]
    );
    assert_eq!(page.next, None);
}

#[tokio::test]
async fn a_file_the_host_altered_is_rebuilt_not_served() {
    let (path, mut store) = fresh_store_at("marks-rebuild", Retentions::defaults());
    store.observe(&[(1, 1_792_489_860_000, fixed("1"))]).unwrap();
    drop(store);
    // The host drops a table, so the next open discards the file and rebuilds it empty.
    Connection::open(&path).unwrap().execute_batch("DROP TABLE backfilled").unwrap();
    let store = Store::open(&path, Retentions::defaults(), mac_key()).unwrap();
    assert!(store.backfilled().unwrap().is_empty());
    let page = store.reader().page(1, Resolution::S1, i64::MIN, i64::MAX, 10, 10).await.unwrap();
    assert!(page.entries.is_empty(), "the rebuilt cache starts empty");
}

#[tokio::test]
async fn a_schema_this_code_did_not_create_is_refused_by_every_read_and_write() {
    let (path, mut store) = fresh_store_at("marks-schema", Retentions::defaults());
    store.observe(&[(1, 1_792_489_860_000, fixed("1"))]).unwrap();
    // The host adds a trigger while the writer holds the file open.
    Connection::open(&path)
        .unwrap()
        .execute_batch("CREATE TRIGGER wipe AFTER INSERT ON marks BEGIN DELETE FROM marks; END")
        .unwrap();
    let reader = store.reader();
    let err = reader.page(1, Resolution::S1, i64::MIN, i64::MAX, 10, 10).await.unwrap_err();
    assert!(format!("{err:#}").contains("did not create"), "{err:#}");
    drop(reader);
    // The writer's next write is rejected too, and changes nothing. The host's trigger never runs.
    let err = store.observe(&[(1, 1_792_489_870_000, fixed("2"))]).expect_err("refused");
    assert!(format!("{err:#}").contains("did not create"), "{err:#}");
    let rows: i64 = store.conn.query_row("SELECT count(*) FROM marks", [], |row| row.get(0)).unwrap();
    assert_eq!(rows, 4, "one sample wrote four resolution buckets, and the refused write added none");
}

#[tokio::test]
async fn every_connection_to_the_cache_runs_defensive_with_an_untrusted_schema() {
    let (path, store) = fresh_store_at("marks-defensive", Retentions::defaults());
    let reader = read_only(&path).unwrap();
    for (side, conn) in [("writer", &store.conn), ("reader", &reader)] {
        use rusqlite::config::DbConfig;
        assert!(conn.db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE).unwrap(), "{side}");
        assert!(!conn.db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER).unwrap(), "{side}");
        assert!(!conn.db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_VIEW).unwrap(), "{side}");
        assert!(!conn.db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA).unwrap(), "{side}");
    }
}

// The schema a fresh file holds is exactly what `open` checks against.
#[tokio::test]
async fn the_schema_is_what_open_expects() {
    let store = fresh_store("marks-expected-schema", Retentions::defaults());
    let conn = Connection::open(&store.path).unwrap();
    assert_eq!(schema_of(&conn).unwrap(), expected_schema());
}

#[tokio::test]
async fn a_row_the_host_rewrote_fails_authentication_before_it_is_served() {
    let (path, mut store) = fresh_store_at("marks-tampered", Retentions::defaults());
    store.observe(&[(1, 1_792_489_860_000, "67000".parse().unwrap())]).unwrap();
    // The host rewrites a price without the enclave key, so reads and the writer's next merge reject the row.
    Connection::open(&path).unwrap().execute("UPDATE marks SET high = '99999' WHERE market = 1", []).unwrap();
    let err = store.reader().page(1, Resolution::S1, i64::MIN, i64::MAX, 10, 10).await.expect_err("served");
    assert!(format!("{err:#}").contains("fails authentication"), "{err:#}");
    let err = store.observe(&[(1, 1_792_489_860_500, "67001".parse().unwrap())]).expect_err("merged");
    assert!(format!("{err:#}").contains("fails authentication"), "{err:#}");
    // A cache written under another key cannot be read, because the tag binds rows to this enclave.
    let other = Store::open(&path, Retentions::defaults(), [0x24; 32]).unwrap();
    let err =
        other.reader().page(1, Resolution::S1, i64::MIN, i64::MAX, 10, 10).await.expect_err("served under another key");
    assert!(format!("{err:#}").contains("fails authentication"), "{err:#}");
}

#[tokio::test]
async fn import_prior_keeps_authenticated_seeded_rows_and_drops_tampered_ones_with_their_markers() {
    let prior_dir = scratch_dir("marks-import-prior");
    let mut prior = Store::open(&prior_dir.join("marks.sqlite"), Retentions::defaults(), mac_key()).unwrap();
    prior.observe(&[(1, 1_792_489_860_000, fixed("3")), (2, 1_792_489_860_000, fixed("5"))]).unwrap();
    prior
        .seed(
            &[Seed {
                market: 1,
                resolution: Resolution::M1,
                ts: 1_792_489_920_000,
                open: fixed("1"),
                high: fixed("2"),
                low: fixed("0"),
                close: fixed("1"),
            }],
            1_792_489_920_000,
        )
        .unwrap();
    prior.mark_backfilled(1, "coinbase", "BTC-USD", 1_792_000_000_000, COVERAGE).unwrap();
    prior.mark_backfilled(2, "coinbase", "ETH-USD", 1_792_000_000_000, COVERAGE).unwrap();
    // The host tampers with a row after the node stops, so the import drops that row.
    Connection::open(prior_dir.join("marks.sqlite"))
        .unwrap()
        .execute("UPDATE marks SET high = '999' WHERE bucket = 1792489920000", [])
        .unwrap();
    drop(prior);

    let (path, mut store) = fresh_store_at("marks-import-fresh", Retentions::defaults());
    // Each market's log-derived sample imports at all four resolutions, and the tampered seeded row is dropped.
    let imported = store.import_prior(&prior_dir.join("marks.sqlite")).unwrap();
    assert_eq!(imported, 8);
    let page = minute(&store, 1).await;
    assert_eq!(page.entries.len(), 1, "{page:?}");
    assert_eq!(page.entries[0].ts, 1_792_489_860_000);
    // Market 1 lost its seeded row, so its marker is not imported and its backfill seeds the market again. Market 2
    // lost no row.
    assert_eq!(store.backfilled().unwrap(), [(2, COVERAGE)].into_iter().collect());
    assert!(path.exists());
}

/// A cache that a run under another key wrote verifies under none of this run's keys. Every row is dropped. The
/// backfill marker of each market that had a row is dropped with the rows. A configured backfill therefore seeds each
/// such market again, as after a `--new-key` start.
#[tokio::test]
async fn a_prior_cache_under_another_key_imports_no_backfill_marker() {
    let prior_dir = scratch_dir("marks-import-other-key");
    let mut prior = Store::open(&prior_dir.join("marks.sqlite"), Retentions::defaults(), [0x43; 32]).unwrap();
    prior.observe(&[(1, 1_792_489_860_000, fixed("3"))]).unwrap();
    prior.mark_backfilled(1, "coinbase", "BTC-USD", 1_792_000_000_000, COVERAGE).unwrap();
    drop(prior);

    let (_path, mut store) = fresh_store_at("marks-import-other-key-fresh", Retentions::defaults());
    assert_eq!(store.import_prior(&prior_dir.join("marks.sqlite")).unwrap(), 0);
    assert!(store.backfilled().unwrap().is_empty(), "a backfill marker outlived its market's rows");
    store.validate_chains().unwrap();
    assert!(minute(&store, 1).await.entries.is_empty());
}

#[tokio::test]
async fn an_unreadable_prior_cache_is_skipped_not_fatal() {
    let prior_dir = scratch_dir("marks-import-corrupt");
    let mut prior = Store::open(&prior_dir.join("marks.sqlite"), Retentions::defaults(), mac_key()).unwrap();
    prior.observe(&[(1, 1_792_489_860_000, fixed("3"))]).unwrap();
    // The host writes a value that the integer column cannot decode.
    Connection::open(prior_dir.join("marks.sqlite"))
        .unwrap()
        .execute("UPDATE marks SET prev_bucket = 'garbage' WHERE market = 1", [])
        .unwrap();
    drop(prior);

    let (_path, mut store) = fresh_store_at("marks-import-corrupt-fresh", Retentions::defaults());
    let imported = store.import_prior(&prior_dir.join("marks.sqlite")).unwrap();
    assert_eq!(imported, 0, "the unreadable prior cache is not imported");
    let page = minute(&store, 1).await;
    assert!(page.entries.is_empty());
    // A prior cache of another schema version is skipped the same way.
    Connection::open(prior_dir.join("marks.sqlite")).unwrap().pragma_update(None, "user_version", 2).unwrap();
    let imported = store.import_prior(&prior_dir.join("marks.sqlite")).unwrap();
    assert_eq!(imported, 0, "the other-version prior cache is not imported");
}

#[tokio::test]
async fn a_prior_cache_of_another_schema_version_is_skipped_whole() {
    let prior_dir = scratch_dir("marks-import-version");
    let prior_path = prior_dir.join("marks.sqlite");
    let mut prior = Store::open(&prior_path, Retentions::defaults(), mac_key()).unwrap();
    prior.observe(&[(1, 1_792_489_860_000, fixed("3"))]).unwrap();
    prior.mark_backfilled(1, "coinbase", "BTC-USD", 1_792_000_000_000, COVERAGE).unwrap();
    drop(prior);
    // Every row verifies and the file reads cleanly. Only the file's schema version differs.
    let prior_conn = Connection::open(&prior_path).unwrap();
    prior_conn.pragma_update(None, "user_version", 2).unwrap();
    let rows: i64 = prior_conn.query_row("SELECT COUNT(*) FROM marks", [], |row| row.get(0)).unwrap();
    assert_eq!(rows, 4, "the prior cache holds rows that would import");
    drop(prior_conn);

    let (_path, mut store) = fresh_store_at("marks-import-version-fresh", Retentions::defaults());
    assert_eq!(store.import_prior(&prior_path).unwrap(), 0);
    assert!(minute(&store, 1).await.entries.is_empty());
    assert!(store.backfilled().unwrap().is_empty(), "the markers of a skipped cache are skipped too");
    let cached: i64 = store.conn.query_row("SELECT COUNT(*) FROM marks", [], |row| row.get(0)).unwrap();
    assert_eq!(cached, 0);
}

const COVERAGE: Coverage =
    Coverage { depths: (86_400_000, 86_400_000, 86_400_000), retentions: (3_600_000, 3_600_000, 3_600_000, None) };
