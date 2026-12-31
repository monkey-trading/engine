use engine_core::eip712::B256;

use super::*;

/// A plan over `anchor`, the store's cap 64, through seq 200.
fn plan(anchor: CheckpointParent) -> LinkPlan {
    LinkPlan { anchor, max: 64, through: 200, epoch: 1, assignment: Assignment::default() }
}

/// A plan's links stand every `max` commands after the anchor, through `through` and no further.
#[test]
fn a_plans_links_stand_every_cap_after_the_anchor() {
    let plan = plan(CheckpointParent { has_checkpoint: true, seq: 10, root: B256::repeat_byte(1) });
    assert_eq!(plan.boundaries().collect::<Vec<_>>(), [74, 138]);
    let short = LinkPlan { through: 73, ..plan };
    assert_eq!(short.boundaries().count(), 0, "no boundary before through");
}

/// With no checkpoint yet, the first link covers the log's first `max` commands, as the store counts them, and the
/// replay holds the anchor, the log's start, from its first command.
#[test]
fn a_plan_from_the_logs_start_covers_its_first_cap_of_commands() {
    let plan = plan(CheckpointParent::default());
    assert_eq!(plan.boundaries().collect::<Vec<_>>(), [63, 127, 191]);
    assert_eq!(plan.anchor.interval_to(63), Some(64), "the first link covers exactly the cap");
    assert!(Taking::new(plan, InputHold::default(), 0).anchored);
}

/// A replay that starts right after the anchor, from a snapshot at it, has the anchor already.
#[test]
fn a_replay_from_the_anchors_snapshot_starts_anchored() {
    let plan = plan(CheckpointParent { has_checkpoint: true, seq: 10, root: B256::repeat_byte(1) });
    assert!(Taking::new(plan, InputHold::default(), 11).anchored);
    assert!(!Taking::new(plan, InputHold::default(), 5).anchored, "a replay from before the anchor reaches it first");
    assert!(!Taking::new(plan, InputHold::default(), 11).done(), "links are still to take");
}
