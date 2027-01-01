//! A posted checkpoint at a seq where the operator's log holds a rebuilt link, judged through a watcher's poll against
//! a real follower's copy: the store's record is held to the link and to the state the replica took at the link's seq,
//! and a copy that has not read the link yet waits for the operator's head before the missing entry pages.

use alloy::primitives::B256;

use super::link_fields_support::{Setup, record_of, segment};
use super::links::{Forged, link_signing, tail};
use super::poll::{block, config};
use crate::log::Offset;
use crate::test_support::{capture_alerts_and_resolutions, scratch_dir};
use crate::watch::check::Held;

/// A record equal to the link and to the state the replica took at the link's seq matches. One that the link matches
/// but whose stamp or inputs digest differ from the replica's state pages, naming the field. The replica refuses a link
/// that signs another prefix, so the copy never holds one.
#[tokio::test]
async fn a_record_is_held_to_the_link_and_to_the_state_the_replica_took_at_its_seq() {
    let cases = [
        ("true", Forged::default(), None),
        ("inputs", Forged { inputs: Some(B256::repeat_byte(0x42)), ..Forged::default() }, Some("inputs")),
        ("stamp", Forged { stamp: Some(7), ..Forged::default() }, Some("stamp")),
    ];
    for (name, forged, field) in cases {
        let setup = Setup::new(&format!("watch-link-fields-{name}"), 14).await;
        let (link, claim) = link_signing(&setup.operator, setup.seq, setup.first, forged);
        let dir = scratch_dir(&format!("watch-link-fields-{name}-data"));
        let cfg = config(&dir);
        let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
        let mut watcher = setup.watcher(&cfg, claim.root);
        let follower = watcher.following.follower().expect("following");
        follower.want_link_roots(Some(setup.cap));
        let tip = follower.last_seq().unwrap();
        let bytes = tail(&setup.operator, tip, Some((setup.seq + 1, &link)));
        follower.take_tail(Offset::start_of(tip), &bytes).unwrap();
        assert!(follower.replica().rebuilt_link(setup.seq).is_some(), "{name}: the replica took the link");
        assert!(follower.replica().root_at(setup.seq).is_some(), "{name}: and the state at its seq");
        // The store keeps what the link signs.
        let signed = follower.replica().rebuilt_link(setup.seq).and_then(|link| link.v3).unwrap();
        watcher.stored.insert((setup.seq, claim.root), record_of(claim.root, &signed));
        watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
        watcher.judge(&setup.observed(claim.root)).unwrap();
        match field {
            None => {
                assert!(alerts.try_recv().is_err(), "{name}: a record the replica's state holds pages nothing");
                assert!(watcher.matched.contains(&(setup.seq, claim.root)), "{name}: matched");
            }
            Some(field) => {
                let paged = alerts.try_recv().unwrap_or_else(|_| panic!("{name}: a page for the record"));
                assert_eq!(paged["alert"], "watch_checkpoint_mismatch", "{name}");
                assert_eq!(paged["field"].as_str(), field, "{name}");
                assert!(!watcher.matched.contains(&(setup.seq, claim.root)), "{name}: not matched");
            }
        }
    }
}

/// A record the link does not match, and no entry of the log stands for, differs from the link the copy holds, naming
/// the first field that differs.
#[tokio::test]
async fn a_record_another_link_signed_differs_from_the_copys_link() {
    let cases = [("prefix", Some(B256::repeat_byte(0x43)), None), ("inputs", None, Some(B256::repeat_byte(0x55)))];
    for (field, prefix, inputs) in cases {
        let setup = Setup::new(&format!("watch-link-fields-other-{field}"), 14).await;
        let (link, claim) = link_signing(&setup.operator, setup.seq, setup.first, Forged::default());
        let dir = scratch_dir(&format!("watch-link-fields-other-{field}-data"));
        let cfg = config(&dir);
        let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
        let mut watcher = setup.watcher(&cfg, claim.root);
        let follower = watcher.following.follower().expect("following");
        follower.want_link_roots(Some(setup.cap));
        let tip = follower.last_seq().unwrap();
        follower.take_tail(Offset::start_of(tip), &tail(&setup.operator, tip, Some((setup.seq + 1, &link)))).unwrap();
        let signed = follower.replica().rebuilt_link(setup.seq).and_then(|link| link.v3).unwrap();
        let mut record = record_of(claim.root, &signed);
        record.prefix = prefix.map_or(record.prefix, |prefix| prefix.0.into());
        record.inputs = inputs.map_or(record.inputs, |inputs| inputs.0.into());
        watcher.stored.insert((setup.seq, claim.root), record);
        watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
        watcher.judge(&setup.observed(claim.root)).unwrap();
        let paged = alerts.try_recv().unwrap_or_else(|_| panic!("{field}: a page for the record"));
        assert_eq!((paged["alert"].as_str(), paged["field"].as_str()), ("watch_checkpoint_mismatch", field));
    }
}

/// A copy that took the state where a link may stand, and has not read the link, which follows the command after its
/// seq, waits for the operator to name a head the copy has passed before the missing entry pages: the copy may yet
/// receive the link. It waits while the copy has yet to pass a head the operator named after the posting was first
/// judged, and pages once it has.
#[tokio::test]
async fn a_copy_waits_for_the_operators_head_before_a_missing_link_pages() {
    let setup = Setup::new("watch-link-fields-wait", 30).await;
    let (_link, claim) = link_signing(&setup.operator, setup.seq, setup.first, Forged::default());
    let dir = scratch_dir("watch-link-fields-wait-data");
    let cfg = config(&dir);
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    let mut watcher = setup.watcher(&cfg, claim.root);
    let (first_head, second_head) = (setup.seq + 3, setup.seq + 6);
    let follower = watcher.following.follower().expect("following");
    follower.want_link_roots(Some(setup.cap));
    let tip = follower.last_seq().unwrap();
    follower.take_tail(Offset::start_of(tip), &segment(&setup.operator, tip, first_head)).unwrap();
    assert!(follower.replica().rebuilt_link(setup.seq).is_none(), "the copy has read no link");
    assert!(follower.replica().root_at(setup.seq).is_some(), "the copy took the state where a link may stand");
    let signed = crate::log::CheckpointV3 {
        prefix: claim.logged,
        stamp: u64::try_from(follower.replica().link_at(setup.seq).unwrap().ts).unwrap(),
        inputs: follower.replica().inputs_at(setup.seq).unwrap(),
        epoch: 1,
        assignment: Default::default(),
        seal_link: B256::ZERO,
        points: B256::ZERO,
    };
    watcher.stored.insert((setup.seq, claim.root), record_of(claim.root, &signed));
    watcher.scan.read(&watcher.chain, block(20), 1_000).await.unwrap();
    let observed = setup.observed(claim.root);

    let head = |at: u64| Offset { seq: at, index: 9 };
    let follower = watcher.following.follower().expect("following");
    assert!(follower.hear_head(head(first_head)));
    watcher.judge(&observed).unwrap();
    assert!(alerts.try_recv().is_err(), "the head the copy is at may predate the link");
    let follower = watcher.following.follower().expect("following");
    assert!(follower.hear_head(head(second_head)));
    watcher.judge(&observed).unwrap();
    assert!(alerts.try_recv().is_err(), "a head past the copy's tip may follow the link");
    let follower = watcher.following.follower().expect("following");
    let tip = follower.last_seq().unwrap();
    follower.take_tail(Offset::start_of(tip), &segment(&setup.operator, tip, second_head)).unwrap();
    watcher.judge(&observed).unwrap();
    assert!(alerts.try_recv().is_err(), "the copy is at the head, not past it");
    let follower = watcher.following.follower().expect("following");
    let tip = follower.last_seq().unwrap();
    follower.take_tail(Offset::start_of(tip), &segment(&setup.operator, tip, second_head + 2)).unwrap();
    watcher.judge(&observed).unwrap();
    let paged = alerts.try_recv().expect("the copy passed the head, and no link came");
    assert_eq!((paged["alert"].as_str(), paged["field"].as_str()), ("watch_checkpoint_mismatch", "entry"));
    assert!(!watcher.matched.contains(&(setup.seq, claim.root)));
}
