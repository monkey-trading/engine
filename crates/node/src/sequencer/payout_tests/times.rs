//! The payouts read names when the vault pays each authorization, the end of its checkpoint's challenge window and
//! when that checkpoint stops being young, from the times the checkpoint worker reads for the checkpoints unpaid
//! authorizations name.

use std::collections::BTreeSet;

use super::*;
use crate::checkpoints::{CheckpointTimes, Health};

const ALL: usize = usize::MAX;

/// The checkpoints whose times the node's gate asks the worker for.
fn wanted(node: &Node) -> BTreeSet<u64> {
    node.seq.gate.as_ref().unwrap().times_wanted.as_ref().unwrap().lock().unwrap().clone()
}

/// The first payout's times as the read names them.
fn read_times(node: &Node) -> (Option<u64>, Option<u64>) {
    let read = node.seq.account_payouts(TRADER, None, ALL);
    (read.payouts[0].payable_from, read.payouts[0].uncapped_from)
}

#[test]
fn a_signed_authorization_asks_for_its_checkpoints_times_and_the_read_names_them() {
    let mut node = Node::new("payouts-times");
    let cp = node.approve();
    let evidence = node.evidence(&cp);
    assert!(wanted(&node).is_empty(), "nothing signed names a checkpoint");
    node.seq.custody_status(Some(cp.seq), Some(Health::Healthy), Some(evidence.clone())).unwrap();
    node.seq.flush().unwrap();
    let signed = node.signed.try_recv().expect("an authorization was signed");
    let seq = signed.authorization.as_ref().unwrap().checkpoint_seq;
    assert_eq!(wanted(&node), BTreeSet::from([seq]));
    assert_eq!(read_times(&node), (None, None), "no time until the worker reads it");

    let times = CheckpointTimes { seq, payable_from: 1_800_003_600, uncapped_from: 1_800_086_400 };
    let unnamed = CheckpointTimes { seq: seq + 100, payable_from: 1, uncapped_from: 2 };
    node.seq.checkpoint_times(vec![times, unnamed]).unwrap();
    assert!(wanted(&node).is_empty(), "a time read is asked for no more");
    assert_eq!(read_times(&node), (Some(1_800_003_600), Some(1_800_086_400)));
    assert_eq!(node.seq.gate.as_ref().unwrap().times.keys().copied().collect::<Vec<_>>(), [seq], "none unnamed kept");

    // Paid, the authorization names nothing, and its checkpoint's times go.
    let mut paid = evidence;
    paid.approvals[0].claimed = true;
    node.seq.custody_status(Some(cp.seq), Some(Health::Healthy), Some(paid)).unwrap();
    assert!(node.seq.gate.as_ref().unwrap().times.is_empty());
    assert!(wanted(&node).is_empty());
}

#[test]
fn a_restart_asks_again_for_the_times_its_recovered_authorizations_name() {
    let mut node = Node::new("payouts-times-restart");
    let cp = node.approve();
    let evidence = node.evidence(&cp);
    node.seq.custody_status(Some(cp.seq), Some(Health::Healthy), Some(evidence.clone())).unwrap();
    node.seq.flush().unwrap();
    let seq = node.signed.try_recv().unwrap().authorization.unwrap().checkpoint_seq;
    let times = CheckpointTimes { seq, payable_from: 1_800_003_600, uncapped_from: 1_800_086_400 };
    node.seq.checkpoint_times(vec![times]).unwrap();

    let mut restarted = node.restart(&cp);
    restarted.seq.custody_status(Some(cp.seq), Some(Health::Healthy), Some(evidence)).unwrap();
    assert_eq!(wanted(&restarted), BTreeSet::from([seq]), "the recovered authorization's checkpoint");
    assert_eq!(read_times(&restarted), (None, None));
    restarted.seq.checkpoint_times(vec![times]).unwrap();
    assert_eq!(read_times(&restarted), (Some(1_800_003_600), Some(1_800_086_400)));
}
