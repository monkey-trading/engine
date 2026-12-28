//! The anchor a gap ends the log at is held to the checkpoint store's record, as a checkpoint a gap's edge proved is.

use super::fixture::Fixture;
use super::*;
use crate::checkpoints::store::StoredCheckpoint;
use crate::sequencer::replay::Proved;

/// Checks the replay `proved` the anchor at `seq` with `root`, the root the log ends at, and that `stored::check`
/// refuses the store's record of it with another root or another inputs digest and accepts the matching one.
pub(super) async fn held_to_the_store(fixture: &Fixture, proved: &[Proved], (seq, root): (u64, B256)) {
    let held = proved.iter().find(|proved| proved.seq == seq).expect("the anchor is proven");
    assert_eq!(held.root, root, "at the root the log ends at");
    let record = |root: B256, inputs: B256| StoredCheckpoint {
        root: root.0.into(),
        prefix: held.prefix.0.into(),
        stamp: held.stamp,
        inputs: inputs.0.into(),
        signer: alloy::primitives::Address::from(fixture.old.address()),
        ..StoredCheckpoint::absent()
    };
    let check = |stored| {
        fixture.chain.stored.lock().unwrap().insert(seq, stored);
        crate::replay_audit::stored::check(&fixture.path, &fixture.chain, proved)
    };
    let refused = check(record(B256::repeat_byte(7), held.inputs)).await.expect_err("another root");
    assert!(format!("{refused:#}").contains("which a gap's edge proved, has root"), "{refused:#}");
    let refused = check(record(held.root, B256::repeat_byte(1))).await.expect_err("another inputs digest");
    assert!(format!("{refused:#}").contains("proved, has inputs"), "{refused:#}");
    let report = check(record(held.root, held.inputs)).await.expect("the store's record of the anchor");
    assert!(report.matched >= 1, "the anchor matches: {report:?}");
}
