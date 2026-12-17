//! A posted head's judgments, against a scripted chain and a real follower's copy: the newest head past the replica's
//! window, and a head the copy does not hold whose ML-DSA half does not verify, paged as forged apart from the
//! operator's own faults.

use std::time::Duration;

use alloy::primitives::B256;

use super::copy::{checkpoints, open, signer};
use super::poll::{FALSE_ROOT, Scripted, block, config, posted, ticks, watcher};
use crate::custody::Observed;
use crate::tee::EnclaveKey;
use crate::test_support::{capture_alerts_and_resolutions, scratch_dir};
use crate::watch::chain::HeadVerdict;
use crate::watch::check::Held;

#[tokio::test]
async fn the_newest_head_is_judged_past_the_replicas_window_and_the_link_of_a_head_it_replaces_is_let_go() {
    let (operator, dir) = (scratch_dir("watch-poll-head-operator"), scratch_dir("watch-poll-head-data"));
    ticks(&operator, 12).await;
    let (seq, root) = checkpoints(&operator)[0];
    let link = open(&operator).replica().link_at(seq).expect("the link at the checkpoint's seq").link;
    let mut observed = Observed {
        at: block(20),
        time: 0,
        signer: signer(),
        epoch: 1,
        latest: Some((seq, root)),
        head: Some((seq, link)),
        finalized: Some(block(20)),
    };
    let cfg = config(&dir);
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let mut watcher = watcher(
        &cfg,
        &operator,
        Scripted { observed, verdict: None, asked: Default::default(), events: vec![posted(seq, root, 5)] },
        0,
    );

    // The checkpoint at the head's seq matches and settles, which lets go of what the replica kept for it but not
    // the head's link; the replica then goes far past both.
    watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
    watcher.read_stored(&observed).await;
    watcher.judge(&observed).unwrap();
    assert_eq!(watcher.scan.settled_through(), 20, "the checkpoint settled");
    watcher.following.follower().unwrap().replica_mut().forget_retained();
    watcher.read_stored(&observed).await;
    watcher.judge(&observed).unwrap();
    assert!(alerts.try_recv().is_err(), "the newest head is still judged against its link, and matches");

    // A newer head replaces it, with the next pass past the checkpoint's block: the replaced head's link is let go.
    watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
    assert!(watcher.scan.events().is_empty(), "the settled checkpoint is not read again");
    let tip = watcher.following.follower().unwrap().last_seq().unwrap();
    observed.head = Some((tip + 10, B256::ZERO));
    watcher.read_stored(&observed).await;
    watcher.judge(&observed).unwrap();
    let replica = watcher.following.follower().unwrap().replica();
    assert_eq!(replica.link_at(seq), None, "the replaced head's link is let go");
}

#[tokio::test]
async fn a_posted_head_the_copy_does_not_hold_pages_as_forged_only_when_its_ml_dsa_half_fails() {
    let operator = scratch_dir("watch-poll-forged-operator");
    // More commands than the replica retains links for, so an early seq's link is gone.
    ticks(&operator, crate::sequencer::replay::RETAINED_LINKS + 40).await;
    let tip = open(&operator).last_seq().unwrap();
    let forged = HeadVerdict::Forged("the ML-DSA half does not verify".to_owned());
    // A false link at a seq the copy holds, a head past its tip, which pages once the grace is over, and a head at a
    // seq whose link the copy no longer retains.
    let cases = [
        ("inside", tip - 1, Some(forged.clone()), "watch_head_forged"),
        ("inside-signed", tip - 1, Some(HeadVerdict::Signed), "watch_head_mismatch"),
        ("inside-unread", tip - 1, None, "watch_head_mismatch"),
        ("ahead", tip + 10, Some(forged.clone()), "watch_head_forged"),
        ("unretained", 10, Some(forged), "watch_head_forged"),
    ];
    for (case, seq, verdict, alert) in cases {
        let dir = scratch_dir(&format!("watch-poll-forged-data-{case}"));
        let mut cfg = config(&dir);
        cfg.log_grace = Duration::ZERO;
        let mut observed = Observed {
            at: block(20),
            time: 0,
            signer: signer(),
            epoch: 1,
            latest: None,
            head: Some((seq, FALSE_ROOT)),
            finalized: Some(block(20)),
        };
        let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
        let chain = Scripted { observed, verdict: verdict.clone(), events: Vec::new(), asked: Default::default() };
        let mut watcher = watcher(&cfg, &operator, chain, 0);
        // Two polls over the same head.
        for _ in 0..2 {
            watcher.check_head(&observed).await;
            watcher.read_stored(&observed).await;
            watcher.judge(&observed).unwrap();
        }
        let paged: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok()).collect();
        assert!(
            paged.iter().any(|page| page["alert"] == alert && page["seq"] == seq.to_string().as_str()),
            "{case}: {alert} for seq {seq}: {paged:?}"
        );
        let others = ["watch_head_forged", "watch_head_mismatch", "watch_log_missing", "watch_head_unchecked"];
        for other in others.into_iter().filter(|other| *other != alert) {
            assert!(!paged.iter().any(|page| page["alert"] == other), "{case}: no {other}: {paged:?}");
        }
        // Each check was asked under the key the copy's seals by the vault's signer verified under; a half read once
        // is not read again for the same head, and one that could not be read is.
        let asked = watcher.chain.asked.lock().unwrap().clone();
        assert_eq!(asked.len(), if verdict.is_some() { 1 } else { 2 }, "{case}: checks asked: {}", asked.len());
        assert!(asked.iter().all(|key| key.as_ref() == Some(EnclaveKey::test_key().pq_public_key())), "{case}");
        // A newer head the copy holds replaces it: the page resolves under the key it was raised with.
        let held = open(&operator).replica().link_at(tip).expect("the tip's link").link;
        observed.head = Some((tip, held));
        watcher.check_head(&observed).await;
        watcher.read_stored(&observed).await;
        watcher.judge(&observed).unwrap();
        let ended: Vec<_> = std::iter::from_fn(|| resolved.try_recv().ok()).collect();
        assert!(
            ended.iter().any(|end| end["alert_resolved"] == alert && end["seq"] == seq.to_string().as_str()),
            "{case}: {alert} resolves: {ended:?}"
        );
    }
}
