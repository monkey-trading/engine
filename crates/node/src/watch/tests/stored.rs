//! What the vault's checkpoint store keeps of a posted checkpoint, judged against the copy: a record that differs from
//! the copy pages Critical `watch_checkpoint_mismatch` naming the seq, every poll it stays, and resolves once the record
//! matches.

use alloy::primitives::{Address, B256};

use super::copy::{checkpoints, open, signer};
use super::poll::{Scripted, block, config, posted, ticks, watcher};
use crate::checkpoints::store::StoredCheckpoint;
use crate::custody::Observed;
use crate::test_support::{capture_alerts_and_resolutions, scratch_dir};

#[tokio::test]
async fn a_stored_prefix_the_copy_does_not_hold_pages_until_it_matches() {
    let (operator, dir) = (scratch_dir("watch-stored-operator"), scratch_dir("watch-stored-data"));
    ticks(&operator, 12).await;
    let (seq, root) = checkpoints(&operator)[0];
    let link = open(&operator).replica().link_at(seq).expect("the link at the checkpoint's seq").link;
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
    // The copy holds no v3 entry at the seq, so the store's prefix is held to the link the replica holds there.
    let record = |prefix: B256| StoredCheckpoint {
        root: alloy::primitives::B256::from(root.0),
        prefix,
        signer: Address::from(signer().0),
        ..StoredCheckpoint::absent()
    };
    for _ in 0..2 {
        watcher.stored.insert((seq, root), record(B256::repeat_byte(0x77)));
        watcher.judge(&observed).unwrap();
        let paged = alerts.try_recv().expect("a page for the stored prefix");
        assert_eq!(paged["alert"], "watch_checkpoint_mismatch");
        assert_eq!(paged["seq"], seq.to_string().as_str());
    }
    assert!(resolved.try_recv().is_err(), "nothing resolves while the record differs");

    watcher.stored.insert((seq, root), record(B256::from(link.0)));
    watcher.judge(&observed).unwrap();
    assert!(alerts.try_recv().is_err(), "a record that matches pages nothing");
    let ended = resolved.try_recv().expect("the episode resolves");
    assert_eq!(ended["alert_resolved"], "watch_checkpoint_mismatch");
    assert!(watcher.matched.contains(&(seq, root)), "the checkpoint matches once its record does");
}
