//! The watcher's reads of published ranges within a poll's budget.

use super::*;

/// A poll spends at most its budget reading published ranges back: once one read has taken it, the rest wait for the
/// next poll, so the checks and challenges go on.
#[tokio::test(start_paused = true)]
async fn a_poll_spends_at_most_its_budget_reading_published_ranges_back() {
    let own = OwnLog::write("watch-availability-budget");
    let fake = Fake::holding(&own);
    publish(&fake, &own, 0);
    publish(&fake, &own, 1);
    *fake.slow.lock().unwrap() = Duration::from_secs(61);
    let ranges = Ranges::default();
    let mut watch = Watch::open(&section(None), &scratch_dir("watch-budget-kept"), 31_337, ranges.clone()).unwrap();
    watch.step(&fake, (AT, 1_000_000), &[], Some(&copy(&own, None))).await;
    assert!(ranges.hold(1200, 2199) && !ranges.hold(2200, 2499), "the second waits once the first took the budget");
    assert_eq!(watch.unread.keys().copied().collect::<Vec<_>>(), [2]);
    watch.step(&fake, (AT, 1_000_000), &[], Some(&copy(&own, None))).await;
    assert!(ranges.hold(2200, 2499), "read back at the next poll");
}

/// A published range a reorganisation undid, its challenge gone from the chain, is not read back.
#[tokio::test]
async fn a_publication_a_reorganisation_undid_is_not_read_back() {
    let own = OwnLog::write("watch-availability-undone");
    let fake = Fake::holding(&own);
    publish(&fake, &own, 1);
    *fake.fail_calls.lock().unwrap() = 1;
    let ranges = Ranges::default();
    let mut watch = Watch::open(&section(None), &scratch_dir("watch-undone-kept"), 31_337, ranges.clone()).unwrap();
    watch.step(&fake, (AT, 1_000_000), &[], Some(&copy(&own, None))).await;
    assert_eq!(watch.unread.keys().copied().collect::<Vec<_>>(), [1], "the first read-back failed");
    fake.challenges.lock().unwrap().clear();
    watch.step(&fake, (AT, 1_000_001), &[], Some(&copy(&own, None))).await;
    assert!(watch.unread.is_empty() && !ranges.hold(2200, 2499), "the undone publication is let go");
}

/// A published challenge a reorganisation replaced at its id with another published one is read back as the new one,
/// not from the read-back queued for the old.
#[tokio::test]
async fn a_publication_replaced_at_its_id_is_read_back_as_the_new_one() {
    let own = OwnLog::write("watch-availability-replaced");
    let fake = Fake::holding(&own);
    publish(&fake, &own, 0);
    *fake.fail_calls.lock().unwrap() = 1;
    let ranges = Ranges::default();
    let mut watch = Watch::open(&section(None), &scratch_dir("watch-replaced-kept"), 31_337, ranges.clone()).unwrap();
    watch.step(&fake, (AT, 1_000_000), &[], Some(&copy(&own, None))).await;
    assert!(!ranges.hold(1200, 2199), "the first read-back failed");
    let other = Fake::holding(&own);
    publish(&other, &own, 1);
    *fake.challenges.lock().unwrap() = other.challenges.lock().unwrap().clone();
    *fake.calls.lock().unwrap() = other.calls.lock().unwrap().clone();
    watch.step(&fake, (AT, 1_000_001), &[], Some(&copy(&own, None))).await;
    assert!(ranges.hold(2200, 2499) && !ranges.hold(1200, 2199), "the new range is kept, from its own record");
}

/// A range read back while the copy cannot be read is kept and holds the copy at once; the comparison waits for the
/// next poll, and the range is not read back again.
#[tokio::test]
async fn a_range_read_back_while_the_copy_cannot_be_read_holds_the_copy_at_once() {
    let own = OwnLog::write("watch-availability-unreadable-copy");
    let fake = Fake::holding(&own);
    publish(&fake, &own, 1);
    let ranges = Ranges::default();
    let mut watch =
        Watch::open(&section(None), &scratch_dir("watch-unreadable-copy-kept"), 31_337, ranges.clone()).unwrap();
    let unreadable = CopyView { dir: scratch_dir("watch-unreadable-copy-none"), ..copy(&own, None) };
    watch.step(&fake, (AT, 1_000_000), &[], Some(&unreadable)).await;
    assert!(ranges.hold(2200, 2499), "held though the comparison failed");
    assert!(watch.unread.is_empty(), "not read back again");
    assert_eq!(watch.unchecked.len(), 1, "compared at the next poll");
}

/// A dropped range whose file cannot be removed is tried again at each poll until it is gone.
#[tokio::test]
async fn a_dropped_range_whose_file_cannot_be_removed_is_tried_again() {
    let own = OwnLog::write("watch-availability-doomed");
    let fake = Fake::holding(&own);
    publish(&fake, &own, 1);
    let dir = scratch_dir("watch-doomed-kept");
    let mut watch = Watch::open(&section(None), &dir, 31_337, Ranges::default()).unwrap();
    watch.step(&fake, (AT, 1_000_000), &[], Some(&copy(&own, None))).await;
    let kept = crate::availability::published::read_dir(&dir.join("published")).unwrap();
    let file = dir.join("published").join(kept[0].file_name());
    // A directory in the file's place, which no file removal takes.
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir_all(file.join("blocker")).unwrap();
    fake.records.lock().unwrap().get_mut(&2499).unwrap().points = FixedBytes::from([8; 32]);
    watch.step(&fake, (AT, 1_000_001), &[], Some(&copy(&own, None))).await;
    assert_eq!(watch.doomed.len(), 1, "kept for the next poll");
    std::fs::remove_dir_all(&file).unwrap();
    std::fs::write(&file, b"").unwrap();
    watch.step(&fake, (AT, 1_000_002), &[], Some(&copy(&own, None))).await;
    assert!(watch.doomed.is_empty() && !file.exists(), "removed at a later poll");
}

/// A dropped range bound again before its file is removed, as when a reorganisation restored its posting and it was
/// read back into the same file, keeps the file.
#[tokio::test]
async fn a_dropped_range_bound_again_keeps_its_file() {
    let own = OwnLog::write("watch-availability-rebound");
    let fake = Fake::holding(&own);
    publish(&fake, &own, 1);
    let dir = scratch_dir("watch-rebound-kept");
    let ranges = Ranges::default();
    let mut watch = Watch::open(&section(None), &dir, 31_337, ranges.clone()).unwrap();
    watch.step(&fake, (AT, 1_000_000), &[], Some(&copy(&own, None))).await;
    let kept = crate::availability::published::read_dir(&dir.join("published")).unwrap();
    watch.doomed.push(kept[0].clone());
    watch.remove_doomed().await;
    assert!(watch.doomed.is_empty(), "no longer dropped");
    assert_eq!(crate::availability::published::read_dir(&dir.join("published")).unwrap().len(), 1, "the file stays");
}

/// A kept range whose posting the first poll after a start cannot read waits for the next poll, then binds the copy.
#[tokio::test]
async fn a_kept_range_whose_posting_cannot_be_read_waits_for_the_next_poll() {
    let own = OwnLog::write("watch-availability-unadmitted");
    let fake = Fake::holding(&own);
    publish(&fake, &own, 1);
    let dir = scratch_dir("watch-unadmitted-kept");
    let mut first = Watch::open(&section(None), &dir, 31_337, Ranges::default()).unwrap();
    first.step(&fake, (AT, 1_000_000), &[], Some(&copy(&own, None))).await;
    let ranges = Ranges::default();
    let mut watch = Watch::open(&section(None), &dir, 31_337, ranges.clone()).unwrap();
    (*fake.fail_records.lock().unwrap(), *fake.fail_calls.lock().unwrap()) = (1, 1);
    watch.step(&fake, (AT, 1_000_001), &[], Some(&copy(&own, None))).await;
    assert!(!ranges.hold(2200, 2499) && watch.unadmitted.len() == 1, "waiting for the next poll");
    watch.step(&fake, (AT, 1_000_002), &[], Some(&copy(&own, None))).await;
    assert!(ranges.hold(2200, 2499) && watch.unadmitted.is_empty(), "bound once its posting is read");
}

/// A removal that does not finish keeps every range it was given, and a file it had already removed is no failure when
/// the range is tried again.
#[tokio::test]
async fn a_removal_that_does_not_finish_keeps_its_ranges() {
    let own = OwnLog::write("watch-availability-unfinished");
    let fake = Fake::holding(&own);
    publish(&fake, &own, 1);
    let dir = scratch_dir("watch-unfinished-kept");
    let mut watch = Watch::open(&section(None), &dir, 31_337, Ranges::default()).unwrap();
    watch.step(&fake, (AT, 1_000_000), &[], Some(&copy(&own, None))).await;
    let published = dir.join("published");
    let kept = crate::availability::published::read_dir(&published).unwrap();
    kept[0].remove(&published).unwrap();
    let unfinished = tokio::task::spawn_blocking(|| -> Vec<_> { panic!("the removal stops") }).await;
    let queued = super::super::read::still_doomed(kept.clone(), unfinished);
    assert_eq!(
        queued.iter().map(crate::availability::published::Published::file_name).collect::<Vec<_>>(),
        [kept[0].file_name()],
        "kept"
    );
    queued[0].remove(&published).unwrap();
}
