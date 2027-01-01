//! The status that a watcher builds from its own state: the last command of its copy, the checkpoint it matched last,
//! whether a majority of its providers agreed at its last read, and each check it runs.

use alloy::primitives::{Address, B256};

use super::copy::{checkpoints, open, signer};
use super::poll::{Scripted, block, config, posted, ticks, watcher};
use crate::checkpoints::store::StoredCheckpoint;
use crate::custody::Observed;
use crate::test_support::scratch_dir;

/// A watcher whose read finds the vault's checkpoint matching its copy reports the copy's last command, the checkpoint
/// and a majority of its providers. Once a read fails, it reports no majority, and it still reports the checkpoint.
#[tokio::test]
async fn the_status_reports_the_copy_the_matched_checkpoint_and_the_providers_last_read() {
    let (operator, dir) = (scratch_dir("watch-status-own-operator"), scratch_dir("watch-status-own-data"));
    ticks(&operator, 12).await;
    let (seq, root) = checkpoints(&operator)[0];
    let held = open(&operator).replica().link_at(seq).expect("the link at the checkpoint's seq");
    let tip = open(&operator).replica().last_seq().expect("the copy's last command");
    let observed = Observed {
        at: block(20),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: Some((seq, root)),
        head: None,
        finalized: Some(block(20)),
    };
    let cfg = config(&dir);
    let chain = Scripted { observed, verdict: None, asked: Default::default(), events: vec![posted(seq, root, 5)] };
    let mut watcher = watcher(&cfg, &operator, chain, 0);
    let before = watcher.status_now();
    assert_eq!(before.copy.map(|copy| copy.seq), Some(tip), "the copy's last command");
    assert!(before.checkpoint.is_none(), "no checkpoint matched yet");
    assert!(!before.providers.majority, "no read yet");
    let checks: Vec<(&str, bool)> = before.checks.iter().map(|check| (check.name.as_str(), check.working)).collect();
    assert_eq!(checks, [("follow", true)], "a watcher with no other section runs only the follow check");

    // The scan reads the chain at a block that the providers agree on. The test then stores the store's record of the
    // checkpoint under an ended signer epoch. The copy matches such a record by the rule in `stored.rs`.
    watcher.observed = Some((observed.at, observed.time, observed.finalized));
    watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
    let record = StoredCheckpoint {
        root: B256::from(root.0),
        prefix: held.link.0.into(),
        stamp: u64::try_from(held.ts).unwrap(),
        signer: Address::from(signer().0),
        epoch: observed.epoch - 1,
        ..StoredCheckpoint::absent()
    };
    watcher.stored.insert((seq, root), record);
    watcher.judge(&observed).unwrap();
    assert!(watcher.matched.contains(&(seq, root)));
    let matched = watcher.status_now();
    let checkpoint = matched.checkpoint.expect("the matched checkpoint");
    assert_eq!((checkpoint.seq, checkpoint.root), (seq, format!("{:#x}", B256::from(root.0))));
    assert!(matched.providers.majority, "the read agreed");

    watcher.unread(&anyhow::anyhow!("no quorum"));
    let unread = watcher.status_now();
    assert!(!unread.providers.majority, "a failed read leaves no majority");
    assert_eq!(unread.checkpoint.map(|checkpoint| checkpoint.seq), Some(seq), "the matched checkpoint stays");
}

/// The follow check fails from a step that finds an operator's log no longer extends the copy. It also fails once no
/// operator has served the stream for three steps. A step that follows an operator ends either failure. A watcher with
/// `[availability]` reports that check too, which fails while the last poll's read of the chain failed.
#[tokio::test]
async fn the_status_reports_each_failing_check_with_its_reason() {
    let (operator, dir) = (scratch_dir("watch-status-checks-operator"), scratch_dir("watch-status-checks-data"));
    ticks(&operator, 2).await;
    let observed = Observed {
        at: block(20),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: None,
        head: None,
        finalized: Some(block(20)),
    };
    let cfg = config(&dir);
    let chain = Scripted { observed, verdict: None, asked: Default::default(), events: Vec::new() };
    let mut watcher = watcher(&cfg, &operator, chain, 0);
    let follow = |watcher: &mut super::super::Watcher<'_, Scripted>| {
        let checks = watcher.status_now().checks;
        let check = checks.into_iter().find(|check| check.name == "follow").expect("the follow check");
        (check.working, check.detail)
    };
    let origin = "https://operator.example".to_owned();

    let rollback = crate::standby::rollback_error("another link at seq 3");
    watcher.following.note(origin.clone(), Err(rollback));
    let detail = Some("the log of https://operator.example no longer extends the copy".to_owned());
    assert_eq!(follow(&mut watcher), (false, detail), "a rollback fails the check");
    watcher.following.note(origin.clone(), Ok(()));
    assert_eq!(follow(&mut watcher), (true, None), "a step that follows ends it");

    for step in 1..=3 {
        watcher.following.note(origin.clone(), Err(anyhow::anyhow!("connection refused")));
        assert_eq!(follow(&mut watcher).0, step < 3, "step {step}");
    }
    let (_, detail) = follow(&mut watcher);
    let detail = detail.expect("a reason");
    assert!(detail.starts_with("no operator served the stream; https://operator.example"), "{detail}");
    watcher.following.note(origin, Ok(()));
    assert_eq!(follow(&mut watcher), (true, None));

    // A watcher with `[availability]` whose read of the chain failed.
    let section = crate::watch::availability::AvailabilityWatch {
        contract: Address::repeat_byte(0x0a),
        grace: std::time::Duration::from_secs(300),
        challenger: None,
        responder: None,
    };
    let ranges = crate::availability::published::Ranges::default();
    let mut availability =
        crate::watch::availability::Watch::open(&section, &dir.join("availability"), 31_337, ranges).unwrap();
    availability.fail_read_for_test("the availability challenges could not be read: no quorum");
    watcher.availability = Some(availability);
    let checks = watcher.status_now().checks;
    let names: Vec<(&str, bool)> = checks.iter().map(|check| (check.name.as_str(), check.working)).collect();
    assert_eq!(names, [("follow", true), ("availability", false)]);
    assert_eq!(checks[1].detail.as_deref(), Some("the availability challenges could not be read: no quorum"));
}

/// A watcher with `[availability.responder]` reports a responder check, which fails once its publications have failed
/// for the time the status allows, and says when the last one landed. A watcher with no responder reports none.
#[tokio::test]
async fn the_status_reports_whether_the_responder_publishes() {
    use crate::watch::availability::respond::{FAILING_AFTER, Health};
    let (operator, dir) = (scratch_dir("watch-status-responder-operator"), scratch_dir("watch-status-responder-data"));
    ticks(&operator, 2).await;
    let observed = Observed {
        at: block(20),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: None,
        head: None,
        finalized: Some(block(20)),
    };
    let cfg = config(&dir);
    let chain = Scripted { observed, verdict: None, asked: Default::default(), events: Vec::new() };
    let mut watcher = watcher(&cfg, &operator, chain, 0);
    let responder = |watcher: &mut super::super::Watcher<'_, Scripted>| {
        let checks = watcher.status_now().checks;
        checks.into_iter().find(|check| check.name == "responder").map(|check| (check.working, check.detail))
    };
    assert_eq!(responder(&mut watcher), None, "no responder is configured");

    let health = std::sync::Arc::new(Health::default());
    watcher.responding = Some(health.clone());
    assert_eq!(responder(&mut watcher), Some((true, None)), "nothing failed");
    health.failed("every provider refused the call".into(), tokio::time::Instant::now());
    assert_eq!(responder(&mut watcher), Some((true, None)), "a publication that failed just now");
    health.landed();
    let long_ago = tokio::time::Instant::now().checked_sub(FAILING_AFTER + std::time::Duration::from_secs(1)).unwrap();
    health.failed("the account has no gas money".into(), long_ago);
    let (working, detail) = responder(&mut watcher).expect("the responder's check");
    let detail = detail.expect("a reason");
    assert!(!working, "failed for longer than the status allows");
    assert!(detail.contains("the account has no gas money") && detail.contains("the last landed at"), "{detail}");
    health.landed();
    assert_eq!(responder(&mut watcher), Some((true, None)), "a publication that landed ends it");
}
