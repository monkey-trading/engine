//! Checks that each source of snapshots has its own budget of offsets and time, that a deferred start goes on from
//! where it stopped, and that a restart starts from the snapshot that the watcher stored.

use super::*;

/// An origin that lists false snapshots uses up only its own offsets, so the next origin's snapshot is pinned. Here the
/// first origin lists every snapshot again under another root, each line twenty times, and the second origin lists the
/// older snapshot alone. The first origin's lines give one candidate at each offset, and each of the two that its
/// budget allows is paged once.
#[tokio::test]
async fn an_origin_that_lists_false_snapshots_leaves_the_next_origin_its_offsets() {
    let (log, honest) = fixture("dispute-snapshot-false-origin");
    let [older, _, _] = publish(&log, &honest, |_, _| {});
    let listed = read_manifest(&honest).unwrap();
    let false_dir = scratch_dir("dispute-snapshot-false-origin-lists");
    std::fs::create_dir_all(&false_dir).unwrap();
    let lines: String = listed
        .iter()
        .flat_map(|listing| {
            let root = format!("0x{}", "ee".repeat(32));
            std::iter::repeat_n(serde_json::to_string(&Listed { root, ..listing.clone() }).unwrap() + "\n", 20)
        })
        .collect();
    std::fs::write(false_dir.join(MANIFEST), lines).unwrap();
    let kept = serde_json::to_string(&listed[0]).unwrap() + "\n";
    std::fs::write(honest.join(MANIFEST), kept).unwrap();

    let (_guard, mut alerts) = capture_alerts();
    let origins = vec![serve_snapshots(&false_dir, None).await, serve_snapshots(&honest, None).await];
    let mut snapshots = Snapshots::from_origins(&honest, origins).trying(2);
    let states = Arc::new(States::new(usize::MAX));
    assert_eq!(snapshots.start(Some(&Vault::of(&log, None)), (&log, DOMAIN), &states).await, Start::Pinned(older + 1));
    let paged: Vec<_> = std::iter::from_fn(|| refusal(&mut alerts)).collect();
    assert_eq!(paged.len(), 2, "one page for each offset of the false origin that its budget allows: {paged:?}");
    assert!(paged.iter().all(|alert| alert["message"].contains("with the listed root")), "{paged:?}");
}

/// An origin that answers nothing uses up only its own time, so the next origin's snapshot is pinned. The slow origin
/// is paged once.
#[tokio::test]
async fn an_origin_that_answers_nothing_leaves_the_next_origin_its_time() {
    let (log, origin) = fixture("dispute-snapshot-slow-origin");
    let [_, _, newest] = publish(&log, &origin, |_, _| {});
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let slow = format!("http://{}", listener.local_addr().unwrap());
    // The connections are held open and never answered.
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((connection, _)) = listener.accept().await {
            held.push(connection);
        }
    });

    let (_guard, mut alerts) = capture_alerts();
    let origins = vec![slow, serve_snapshots(&origin, None).await];
    let waited = Duration::from_millis(500);
    let mut snapshots = Snapshots::from_origins(&origin, origins).waiting(waited, READ_WAIT);
    let states = Arc::new(States::new(usize::MAX));
    let started = snapshots.start(Some(&Vault::of(&log, None)), (&log, DOMAIN), &states).await;
    assert_eq!(started, Start::Pinned(newest + 1));
    let alert = refusal(&mut alerts).expect("the slow origin is paged");
    assert!(alert["message"].contains("took longer than"), "{alert:?}");
    assert!(refusal(&mut alerts).is_none(), "nothing else is paged");
}

/// A start that a failed read deferred goes on from where it stopped. The newest snapshot is rejected and paged at the
/// first poll, and the read of the middle one's record fails. The polls after it neither fetch nor page the newest
/// again, and the middle one is pinned once its record reads.
#[tokio::test]
async fn a_deferred_start_goes_on_from_where_it_stopped() {
    let (log, origin) = fixture("dispute-snapshot-progress");
    let [_, middle, newest] = publish(&log, &origin, |_, _| {});
    alter_served(&origin, newest);
    let vault = Vault::of(&log, None);
    vault.unread_at.lock().unwrap().insert(middle);
    let (_guard, mut alerts) = capture_alerts();
    let mut snapshots = Snapshots::served(&origin).await;
    let states = Arc::new(States::new(usize::MAX));
    for poll in 0..2 {
        assert_eq!(snapshots.start(Some(&vault), (&log, DOMAIN), &states).await, Start::Later, "poll {poll}");
    }
    vault.unread_at.lock().unwrap().clear();
    assert_eq!(snapshots.start(Some(&vault), (&log, DOMAIN), &states).await, Start::Pinned(middle + 1));
    let paged: Vec<_> = std::iter::from_fn(|| refusal(&mut alerts)).collect();
    assert_eq!(paged.len(), 1, "the newest snapshot is paged once: {paged:?}");
    assert!(paged[0]["message"].contains("not the state its signature covers"), "{paged:?}");
}

/// A restart with no origin starts from the snapshot that the last start stored. A stored snapshot that no longer
/// stands is rejected, paged and removed from the directory, and the follower then replays the whole copy.
#[tokio::test]
async fn a_restart_starts_from_the_stored_snapshot() {
    let (log, origin) = fixture("dispute-snapshot-restart");
    let [_, _, newest] = publish(&log, &origin, |_, _| {});
    let vault = Vault::of(&log, None);
    let mut snapshots = Snapshots::served(&origin).await;
    let states = Arc::new(States::new(usize::MAX));
    assert_eq!(snapshots.start(Some(&vault), (&log, DOMAIN), &states).await, Start::Pinned(newest + 1));

    let (dir, client) = (snapshots.dir.clone(), crate::standby::archive::archive_client(false).unwrap());
    let mut restarted = Snapshots::new(dir.clone(), client.clone(), Vec::new(), None);
    let states = Arc::new(States::new(usize::MAX));
    assert_eq!(restarted.start(Some(&vault), (&log, DOMAIN), &states).await, Start::Pinned(newest + 1));
    assert_eq!(states.pinned(), Some(newest + 1));

    alter_served(&dir, newest);
    let (_guard, mut alerts) = capture_alerts();
    let mut restarted = Snapshots::new(dir.clone(), client, Vec::new(), None);
    let states = Arc::new(States::new(usize::MAX));
    assert_eq!(restarted.start(Some(&vault), (&log, DOMAIN), &states).await, Start::Whole);
    let alert = refusal(&mut alerts).expect("the stored snapshot's rejection is paged");
    assert!(alert["message"].contains("not the state its signature covers"), "{alert:?}");
    assert!(listed(&dir).is_empty(), "the rejected snapshot is no longer listed");
    let file = read_manifest(&origin).unwrap().into_iter().find(|listing| listing.seq == newest).unwrap().file;
    assert!(!dir.join(file).exists(), "the rejected snapshot's file is removed");
}
