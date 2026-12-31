use engine_core::eip712::B256;

use super::*;

/// A plan's links stand every `max` commands after the anchor, through `through` and no further.
#[test]
fn a_plans_links_stand_every_cap_after_the_anchor() {
    let anchor = CheckpointParent { has_checkpoint: true, seq: 10, root: B256::repeat_byte(1) };
    let plan = LinkPlan { anchor, max: 64, through: 200, epoch: 1, keys: None, sealed: None };
    assert_eq!(plan.boundaries().collect::<Vec<_>>(), [74, 138]);
    let short = LinkPlan { through: 73, ..plan };
    assert_eq!(short.boundaries().count(), 0, "no boundary before through");
}

/// A replay that starts right after the anchor, from a snapshot at it, has the anchor already.
#[test]
fn a_replay_from_the_anchors_snapshot_starts_anchored() {
    let anchor = CheckpointParent { has_checkpoint: true, seq: 10, root: B256::repeat_byte(1) };
    let plan = LinkPlan { anchor, max: 64, through: 200, epoch: 1, keys: None, sealed: None };
    assert!(Taking::new(plan, 11).anchored);
    assert!(!Taking::new(plan, 5).anchored, "a replay from before the anchor reaches it first");
    assert!(!Taking::new(plan, 11).done(), "links are still to take");
}
