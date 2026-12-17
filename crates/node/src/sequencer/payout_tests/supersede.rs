//! A payout proved at a checkpoint the vault refuses for good is proved again at the next checkpoint, signed over the
//! refused one's parent, and its authorization names that checkpoint.

use super::*;

#[test]
fn a_payout_proved_at_a_superseded_checkpoint_is_proved_and_released_at_the_next() {
    let mut node = Node::new("payout-superseded");
    let refused = node.approve();
    node.seq.flush().unwrap();
    let key = (TRADER, 1);
    let proved = |node: &Node| node.seq.gate.as_ref().unwrap().payouts[&key].proof.as_ref().map(|proof| proof.seq);
    assert_eq!(proved(&node), Some(refused.seq), "proved at the checkpoint covering the approval");
    node.seq.checkpoint_superseded(&refused, None).unwrap();
    assert_eq!(proved(&node), None, "a proof at the refused checkpoint names a root the vault never holds");
    assert!(node.seq.gate.as_ref().unwrap().unproved.contains(&key));

    node.seq.sequence(Command::Tick).unwrap();
    node.seq.checkpoint().unwrap();
    node.seq.flush().unwrap();
    let next = node.last_checkpoint();
    assert_eq!((next.parent, proved(&node)), (refused.parent, Some(next.seq)), "proved at the next checkpoint");
    node.seq.checkpoint_status(Some(next.seq), Some(crate::checkpoints::Health::Healthy)).unwrap();
    let mut evidence = node.evidence(&next);
    evidence.approvals[0].approval.approved_seq = refused.seq;
    node.seq.release_payouts(&evidence).unwrap();
    node.seq.flush().unwrap();
    let released = log_entries(&node.dir).into_iter().find_map(|entry| match entry {
        LogEntry::Withdrawal(withdrawal) => withdrawal.authorization,
        _ => None,
    });
    assert_eq!(released.map(|authorization| authorization.checkpoint_seq), Some(next.seq));
}
