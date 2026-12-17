//! What the vault's checkpoint store keeps of a posted checkpoint, judged against the copy: a record that differs from
//! the copy, or that no checkpoint of the log stands for, pages Critical `watch_checkpoint_mismatch` naming the seq and
//! the field, every poll it stays, and resolves once it no longer shows.

use alloy::primitives::{Address, B256};

use super::copy::{checkpoints, open, signer};
use super::poll::{Scripted, block, config, posted, ticks, watcher};
use crate::checkpoints::store::StoredCheckpoint;
use crate::custody::Observed;
use crate::test_support::{capture_alerts_and_resolutions, scratch_dir};

/// A record whose prefix the copy does not hold pages, naming the field; one in the vault's current epoch that holds
/// the copy's prefix, stamp and a zero inputs digest pages too, as the log the copy has read past holds no v3
/// checkpoint at the seq to stand for its other fields; and one an ended epoch's key posted matches, as a promotion
/// leaves the outgoing key's last checkpoint with no entry, which resolves the episode.
#[tokio::test]
async fn a_stored_record_the_copy_does_not_hold_pages_unless_an_ended_epoch_posted_it() {
    let (operator, dir) = (scratch_dir("watch-stored-operator"), scratch_dir("watch-stored-data"));
    ticks(&operator, 12).await;
    let (seq, root) = checkpoints(&operator)[0];
    let held = open(&operator).replica().link_at(seq).expect("the link at the checkpoint's seq");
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
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let chain = Scripted { observed, verdict: None, asked: Default::default(), events: vec![posted(seq, root, 5)] };
    let mut watcher = watcher(&cfg, &operator, chain, 0);
    watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
    // The copy holds no v3 entry at the seq, so the store's record is held to the command the replica holds there.
    let record = |prefix: B256| StoredCheckpoint {
        root: alloy::primitives::B256::from(root.0),
        prefix,
        stamp: u64::try_from(held.ts).unwrap(),
        signer: Address::from(signer().0),
        epoch: observed.epoch,
        ..StoredCheckpoint::absent()
    };
    for (prefix, field) in
        [(B256::repeat_byte(0x77), "prefix"), (B256::repeat_byte(0x77), "prefix"), (held.link.0.into(), "entry")]
    {
        watcher.stored.insert((seq, root), record(prefix));
        watcher.judge(&observed).unwrap();
        let paged = alerts.try_recv().expect("a page for the stored record");
        assert_eq!(paged["alert"], "watch_checkpoint_mismatch");
        assert_eq!((paged["seq"].as_str(), paged["field"].as_str()), (seq.to_string().as_str(), field));
    }
    // Each field is an episode of its own: the prefix's ends as the entry's opens.
    let ended = resolved.try_recv().expect("the prefix's episode resolves");
    assert_eq!((ended["alert_resolved"].as_str(), ended["field"].as_str()), ("watch_checkpoint_mismatch", "prefix"));
    assert!(resolved.try_recv().is_err(), "nothing else resolves while the record differs");

    watcher.stored.insert((seq, root), StoredCheckpoint { epoch: observed.epoch - 1, ..record(held.link.0.into()) });
    watcher.judge(&observed).unwrap();
    assert!(alerts.try_recv().is_err(), "an ended epoch's unlogged checkpoint pages nothing");
    let ended = resolved.try_recv().expect("the entry's episode resolves");
    assert_eq!((ended["alert_resolved"].as_str(), ended["field"].as_str()), ("watch_checkpoint_mismatch", "entry"));
    assert!(watcher.matched.contains(&(seq, root)));
}
