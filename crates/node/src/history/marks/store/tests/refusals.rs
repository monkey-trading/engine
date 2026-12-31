//! These tests check that the writer and the recovery reset reject a host deletion rather than heal it, whatever
//! shape the hole takes. The shapes are a recreated bucket, a batch that fills above the hole, a prune that could set
//! a new floor over it, and a reset row that records it.

use rusqlite::Connection;

use super::*;

#[tokio::test]
async fn a_seed_batch_recreating_a_deleted_bucket_and_filling_above_it_refuses() {
    let (path, mut store) = fresh_store_at("marks-chain-seed-batch-refill", Retentions::defaults());
    let market = 1;
    let base = 1_792_489_860_000;
    store
        .observe(&[
            (market, base, fixed("1")),
            (market, base + 60_000, fixed("2")),
            (market, base + 120_000, fixed("3")),
            (market, base + 180_000, fixed("4")),
        ])
        .unwrap();
    // The test calls the buckets at 0, 1, 2 and 3 minutes after `base` A, B, C and D. X is the bucket at 90
    // seconds. The host deletes B. A backfill batch that recreates B and also fills X, between B and C, would let X's
    // re-link close the gap through the recreated B. The batch is rejected, because the row above can only link to a
    // bucket that existed before the batch.
    Connection::open(&path)
        .unwrap()
        .execute("DELETE FROM marks WHERE market = 1 AND resolution = 1 AND bucket = ?1", [base + 60_000])
        .unwrap();
    let err = store
        .seed(
            &[
                Seed {
                    market,
                    resolution: Resolution::M1,
                    ts: base + 60_000,
                    open: fixed("9"),
                    high: fixed("9"),
                    low: fixed("9"),
                    close: fixed("9"),
                },
                Seed {
                    market,
                    resolution: Resolution::M1,
                    ts: base + 90_000,
                    open: fixed("8"),
                    high: fixed("8"),
                    low: fixed("8"),
                    close: fixed("8"),
                },
            ],
            base + 180_000,
        )
        .expect_err("healed a deletion through a batch");
    assert!(format!("{err:#}").contains("does not name the bucket below it"), "{err:#}");
}

#[tokio::test]
async fn a_reset_refuses_to_launder_a_deletion_through_a_row_it_removes() {
    let (path, mut store) = fresh_store_at("marks-chain-reset-launder", Retentions::defaults());
    let market = 1;
    let base = 1_792_489_860_000;
    // A is log-derived, B is seeded, C is log-derived and D is seeded. B is the interior seeded bucket.
    store.observe(&[(market, base, fixed("1"))]).unwrap();
    store
        .seed(
            &[Seed {
                market,
                resolution: Resolution::M1,
                ts: base + 60_000,
                open: fixed("2"),
                high: fixed("2"),
                low: fixed("2"),
                close: fixed("2"),
            }],
            base + 60_000,
        )
        .unwrap();
    store.observe(&[(market, base + 120_000, fixed("3"))]).unwrap();
    store
        .seed(
            &[Seed {
                market,
                resolution: Resolution::M1,
                ts: base + 180_000,
                open: fixed("4"),
                high: fixed("4"),
                low: fixed("4"),
                close: fixed("4"),
            }],
            base + 180_000,
        )
        .unwrap();
    // The host deletes the interior seeded bucket B. The reset does not re-chain D over the hole, because C's own link
    // points to the missing B. The reset rebuilds the derived cache from nothing instead, so the deletion cannot be
    // laundered into a chain that can be served.
    Connection::open(&path)
        .unwrap()
        .execute("DELETE FROM marks WHERE market = 1 AND resolution = 1 AND bucket = ?1", [base + 60_000])
        .unwrap();
    store.reset_log_derived().unwrap();
    let page = minute(&store, market).await;
    assert!(page.entries.is_empty(), "the refused reset rebuilt the cache empty");
}

#[tokio::test]
async fn a_prune_refuses_to_erase_the_row_recording_a_host_deletion() {
    let (path, mut store) = fresh_store_at("marks-chain-prune-launder", hour_retentions());
    let market = 1;
    let base = 1_792_489_860_000;
    store
        .observe(&[
            (market, base, fixed("1")),
            (market, base + 60_000, fixed("2")),
            (market, base + 120_000, fixed("3")),
            (market, base + 180_000, fixed("4")),
        ])
        .unwrap();
    // The buckets A to D are at 0, 1, 2 and 3 minutes after `base`. The host deletes the interior bucket B. A flush
    // whose horizon passes C would delete the row that still records the hole. The prune is rejected, because the
    // expiring prefix's own links must be intact before the delete erases them.
    Connection::open(&path)
        .unwrap()
        .execute("DELETE FROM marks WHERE market = 1 AND resolution = 1 AND bucket = ?1", [base + 60_000])
        .unwrap();
    let err =
        store.observe(&[(market, base + 3_780_000, fixed("5"))]).expect_err("erased the record of a host deletion");
    assert!(format!("{err:#}").contains("already missing"), "{err:#}");
}

#[tokio::test]
async fn a_malformed_end_tag_fails_the_read_instead_of_aborting() {
    let (path, mut store) = fresh_store_at("marks-chain-malformed-tag", Retentions::defaults());
    let market = 1;
    let base = 1_792_489_860_000;
    store.observe(&[(market, base, fixed("1"))]).unwrap();
    // The host truncates the head row's tag to one byte. The read must fail like any other corruption and never
    // panic, because release builds abort on a panic.
    Connection::open(&path)
        .unwrap()
        .execute("UPDATE marks SET tag = x'01' WHERE market = 1 AND resolution = 1", [])
        .unwrap();
    let err = store
        .reader()
        .page(market, Resolution::M1, i64::MIN, i64::MAX, 10, 10)
        .await
        .expect_err("served a malformed tag");
    assert!(format!("{err:#}").contains("chain ends"), "{err:#}");
}

#[tokio::test]
async fn a_prune_refuses_an_edited_link_even_below_the_horizon() {
    let (path, mut store) = fresh_store_at("marks-chain-prune-edited", hour_retentions());
    let market = 1;
    let base = 1_792_489_860_000;
    store
        .observe(&[
            (market, base, fixed("1")),
            (market, base + 60_000, fixed("2")),
            (market, base + 120_000, fixed("3")),
            (market, base + 180_000, fixed("4")),
        ])
        .unwrap();
    // The host deletes B and edits C's link to skip the hole, without the tag that binds the link. The edited row
    // fails authentication, and the prune fails rather than delete the row.
    let host = Connection::open(&path).unwrap();
    host.execute("DELETE FROM marks WHERE market = 1 AND resolution = 1 AND bucket = ?1", [base + 60_000]).unwrap();
    host.execute(
        "UPDATE marks SET prev_bucket = ?1 WHERE market = 1 AND resolution = 1 AND bucket = ?2",
        [base, base + 120_000],
    )
    .unwrap();
    drop(host);
    let err = store.observe(&[(market, base + 3_780_000, fixed("5"))]).expect_err("erased an edited row's record");
    assert!(format!("{err:#}").contains("fails authentication"), "{err:#}");
}

#[tokio::test]
async fn a_backfill_refuses_to_relink_a_restored_floor_row() {
    let (path, mut store) = fresh_store_at("marks-chain-restored-floor", Retentions::defaults());
    let market = 1;
    let base = 1_792_489_860_000;
    // C is the floor beneath D. Capture the authentic version of C's row, whose link is NULL.
    store.observe(&[(market, base + 120_000, fixed("3")), (market, base + 180_000, fixed("4"))]).unwrap();
    let old_tag: Vec<u8> = Connection::open(&path)
        .unwrap()
        .query_row(
            "SELECT tag FROM marks WHERE market = 1 AND resolution = 1 AND bucket = ?1",
            [base + 120_000],
            |row| row.get(0),
        )
        .unwrap();
    // A backfill seeds A and B below C. C re-links over them and the floor anchor moves down to A. The head stays at
    // D.
    store
        .seed(
            &[
                Seed {
                    market,
                    resolution: Resolution::M1,
                    ts: base,
                    open: fixed("1"),
                    high: fixed("1"),
                    low: fixed("1"),
                    close: fixed("1"),
                },
                Seed {
                    market,
                    resolution: Resolution::M1,
                    ts: base + 60_000,
                    open: fixed("2"),
                    high: fixed("2"),
                    low: fixed("2"),
                    close: fixed("2"),
                },
            ],
            base + 180_000,
        )
        .unwrap();
    // The host deletes B and restores C's captured floor row, including its tag. The ends still match the committed
    // anchors, but reads reject the broken chain. A backfill retry that recreates B must not re-link the restored row
    // over the hole.
    let host = Connection::open(&path).unwrap();
    host.execute("DELETE FROM marks WHERE market = 1 AND resolution = 1 AND bucket = ?1", [base + 60_000]).unwrap();
    host.execute(
        "UPDATE marks SET prev_bucket = NULL, prev_tag = NULL, tag = ?1 WHERE market = 1 AND resolution = 1 AND bucket = ?2",
        rusqlite::params![old_tag, base + 120_000],
    )
    .unwrap();
    drop(host);
    let page = store.reader().page(market, Resolution::M1, i64::MIN, i64::MAX, 10, 10).await;
    assert!(page.is_err(), "the restored floor row refuses reads");
    let err = store
        .seed(
            &[Seed {
                market,
                resolution: Resolution::M1,
                ts: base + 60_000,
                open: fixed("2"),
                high: fixed("2"),
                low: fixed("2"),
                close: fixed("2"),
            }],
            base + 180_000,
        )
        .expect_err("re-linked a restored floor row");
    // The restored row fails its pin before its link is read.
    assert!(format!("{err:#}").contains("not the version committed for it"), "{err:#}");
}

#[tokio::test]
async fn a_seed_batch_relinking_past_a_surviving_older_row_refuses() {
    let (path, mut store) = fresh_store_at("marks-chain-run-below-survivor", Retentions::defaults());
    let market = 1;
    let base = 1_792_489_860_000;
    // C is the floor beneath D. Capture C's authentic row, whose link is NULL.
    store.observe(&[(market, base + 120_000, fixed("3")), (market, base + 180_000, fixed("4"))]).unwrap();
    let old_tag: Vec<u8> = Connection::open(&path)
        .unwrap()
        .query_row(
            "SELECT tag FROM marks WHERE market = 1 AND resolution = 1 AND bucket = ?1",
            [base + 120_000],
            |row| row.get(0),
        )
        .unwrap();
    // A backfill seeds A, B1 and B2 below C.
    store
        .seed(
            &[
                Seed {
                    market,
                    resolution: Resolution::M1,
                    ts: base,
                    open: fixed("1"),
                    high: fixed("1"),
                    low: fixed("1"),
                    close: fixed("1"),
                },
                Seed {
                    market,
                    resolution: Resolution::M1,
                    ts: base + 30_000,
                    open: fixed("2"),
                    high: fixed("2"),
                    low: fixed("2"),
                    close: fixed("2"),
                },
                Seed {
                    market,
                    resolution: Resolution::M1,
                    ts: base + 60_000,
                    open: fixed("9"),
                    high: fixed("9"),
                    low: fixed("9"),
                    close: fixed("9"),
                },
            ],
            base + 180_000,
        )
        .unwrap();
    // The host deletes B1 and B2 and restores C's captured floor row, while the existing A survives below. A backfill
    // retry that recreates both must not re-link C over A's head.
    let host = Connection::open(&path).unwrap();
    host.execute(
        "DELETE FROM marks WHERE market = 1 AND resolution = 1 AND bucket IN (?1, ?2)",
        [base + 30_000, base + 60_000],
    )
    .unwrap();
    host.execute(
        "UPDATE marks SET prev_bucket = NULL, prev_tag = NULL, tag = ?1 WHERE market = 1 AND resolution = 1 AND bucket = ?2",
        rusqlite::params![old_tag, base + 120_000],
    )
    .unwrap();
    drop(host);
    let err = store
        .seed(
            &[
                Seed {
                    market,
                    resolution: Resolution::M1,
                    ts: base + 30_000,
                    open: fixed("2"),
                    high: fixed("2"),
                    low: fixed("2"),
                    close: fixed("2"),
                },
                Seed {
                    market,
                    resolution: Resolution::M1,
                    ts: base + 60_000,
                    open: fixed("9"),
                    high: fixed("9"),
                    low: fixed("9"),
                    close: fixed("9"),
                },
            ],
            base + 180_000,
        )
        .expect_err("re-linked over a surviving older row");
    // The restored row fails its pin before its link is read.
    assert!(format!("{err:#}").contains("not the version committed for it"), "{err:#}");
}

#[tokio::test]
async fn a_prune_refuses_to_publish_a_restored_row_as_the_new_floor() {
    let (path, mut store) = fresh_store_at("marks-chain-prune-restored-floor", hour_retentions());
    let market = 1;
    let base = 1_792_489_860_000;
    // C is the floor beneath D. Capture C's authentic row, whose link is NULL, then seed A and B below C.
    store.observe(&[(market, base + 120_000, fixed("3")), (market, base + 180_000, fixed("4"))]).unwrap();
    let old_tag: Vec<u8> = Connection::open(&path)
        .unwrap()
        .query_row(
            "SELECT tag FROM marks WHERE market = 1 AND resolution = 1 AND bucket = ?1",
            [base + 120_000],
            |row| row.get(0),
        )
        .unwrap();
    store
        .seed(
            &[
                Seed {
                    market,
                    resolution: Resolution::M1,
                    ts: base,
                    open: fixed("1"),
                    high: fixed("1"),
                    low: fixed("1"),
                    close: fixed("1"),
                },
                Seed {
                    market,
                    resolution: Resolution::M1,
                    ts: base + 60_000,
                    open: fixed("2"),
                    high: fixed("2"),
                    low: fixed("2"),
                    close: fixed("2"),
                },
            ],
            base + 180_000,
        )
        .unwrap();
    // The host deletes B and restores C's captured floor row. A flush whose horizon passes A and the hole must not
    // publish the restored row as the new floor.
    let host = Connection::open(&path).unwrap();
    host.execute("DELETE FROM marks WHERE market = 1 AND resolution = 1 AND bucket = ?1", [base + 60_000]).unwrap();
    host.execute(
        "UPDATE marks SET prev_bucket = NULL, prev_tag = NULL, tag = ?1 WHERE market = 1 AND resolution = 1 AND bucket = ?2",
        rusqlite::params![old_tag, base + 120_000],
    )
    .unwrap();
    drop(host);
    let err =
        store.observe(&[(market, base + 3_720_000, fixed("5"))]).expect_err("published a restored row as the floor");
    assert!(format!("{err:#}").contains("names nothing"), "{err:#}");
}

#[tokio::test]
async fn a_prune_refuses_a_floor_that_skips_the_last_deleted_bucket() {
    let (path, mut store) = fresh_store_at("marks-chain-prune-skip-last", hour_retentions());
    let market = 1;
    let base = 1_792_489_860_000;
    store
        .observe(&[
            (market, base, fixed("1")),
            (market, base + 60_000, fixed("2")),
            (market, base + 120_000, fixed("3")),
            (market, base + 180_000, fixed("4")),
        ])
        .unwrap();
    // The buckets Y, Z and A are at 0, 1 and 2 minutes after `base`. The host deletes Z, which lies between the oldest
    // row Y and A, and leaves A pointing to Z. A flush whose horizon passes only Y must not make A the new floor,
    // because A's authentic link points to Z, which this prune did not delete.
    Connection::open(&path)
        .unwrap()
        .execute("DELETE FROM marks WHERE market = 1 AND resolution = 1 AND bucket = ?1", [base + 60_000])
        .unwrap();
    let err =
        store.observe(&[(market, base + 3_660_000, fixed("5"))]).expect_err("re-floored over a hole below the horizon");
    assert!(format!("{err:#}").contains("not the last this prune deleted"), "{err:#}");
}

#[tokio::test]
async fn a_prune_refuses_a_floor_linking_an_earlier_deleted_bucket() {
    let (path, mut store) = fresh_store_at("marks-chain-prune-earlier-link", hour_retentions());
    let market = 1;
    let base = 1_792_489_860_000;
    // Write A and C first, so C's authentic row links to A. Then write B between them, so C re-links to B.
    store.observe(&[(market, base, fixed("1")), (market, base + 120_000, fixed("3"))]).unwrap();
    let (old_tag, old_prev_tag): (Vec<u8>, Vec<u8>) = Connection::open(&path)
        .unwrap()
        .query_row(
            "SELECT tag, prev_tag FROM marks WHERE market = 1 AND resolution = 1 AND bucket = ?1",
            [base + 120_000],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    store.observe(&[(market, base + 180_000, fixed("4"))]).unwrap();
    store.observe(&[(market, base + 60_000, fixed("2"))]).unwrap();
    // The host restores C's captured row that links to A, while B survives. A flush whose horizon passes A and B must
    // be rejected, because C's authentic link points to a bucket earlier than the last one deleted.
    let host = Connection::open(&path).unwrap();
    host.execute(
        "UPDATE marks SET prev_bucket = ?1, tag = ?2, prev_tag = ?3 WHERE market = 1 AND resolution = 1 AND bucket = ?4",
        rusqlite::params![base, old_tag, old_prev_tag, base + 120_000],
    )
    .unwrap();
    drop(host);
    let err = store
        .observe(&[(market, base + 3_720_000, fixed("5"))])
        .expect_err("published a floor linking an earlier bucket");
    assert!(format!("{err:#}").contains("not the last this prune deleted"), "{err:#}");
}
