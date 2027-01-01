//! A custody-backed signer history that starts at a daily snapshot's checkpoint, against one from the log's start.

use std::collections::BTreeSet;

use super::fixture::{Fixture, checkpoint_parent};
use crate::checkpoints::{Prior, SignerHistory, accepted_history};
use crate::log::{Checkpoint, CheckpointParent, LogEntry};

/// A signer history started at a daily snapshot's checkpoint authenticates what one from the log's start does: the
/// chain from that checkpoint to the vault's anchor, the epochs of the earlier signers the snapshot carries, and, read
/// from the vault, a checkpoint before it that a typed payout names with its signer's epoch; a payout naming a
/// checkpoint the vault never accepted is refused.
#[tokio::test]
async fn a_signer_history_from_a_snapshots_checkpoint_is_the_one_from_the_start() {
    let fixture = Fixture::new("audit-history-from-snapshot");
    let (first, anchor) = (fixture.first(), fixture.parent());
    let checkpoints: Vec<Checkpoint> = fixture
        .entries
        .iter()
        .filter_map(|entry| match entry {
            LogEntry::Checkpoint(checkpoint) => Some(checkpoint.clone()),
            _ => None,
        })
        .collect();
    let (chain, at, domain) = (&fixture.chain, &fixture.chain.at, fixture.domain);
    let epochs = BTreeSet::from([1, 2]);
    let none = Prior::default();
    let whole = (anchor, CheckpointParent::default(), &none);
    let whole = accepted_history(chain, at, domain, whole, &checkpoints, (epochs.clone(), BTreeSet::new())).await;
    let prior = Prior { signers: BTreeSet::from([first.signer.parse().unwrap()]), ..Default::default() };
    let start = (anchor, checkpoint_parent(&first), &prior);
    let earlier = BTreeSet::from([first.seq]);
    let from = accepted_history(chain, at, domain, start, &checkpoints[1..], (epochs.clone(), earlier)).await;
    let (whole, from) = (whole.unwrap(), from.unwrap());
    assert_eq!(from.epochs, whole.epochs, "the signer epochs");
    let seqs =
        |history: &SignerHistory| history.checkpoints.iter().map(|accepted| accepted.seq).collect::<BTreeSet<_>>();
    assert!(seqs(&from).contains(&first.seq), "the checkpoint before the snapshot's, read from the vault");
    assert_eq!(seqs(&from), seqs(&whole), "the checkpoints a payout may name");
    // With no payout naming an epoch, the earlier signer the snapshot carries still brings its epoch in, as the
    // log's earlier checkpoints do for a history from the log's start.
    let bare = accepted_history(chain, at, domain, start, &checkpoints[1..], (BTreeSet::new(), BTreeSet::new())).await;
    assert_eq!(bare.unwrap().epochs, whole.epochs, "the earlier signer's epoch");
    let unknown = BTreeSet::from([first.seq + 1_000]);
    let refused = accepted_history(chain, at, domain, start, &checkpoints[1..], (epochs, unknown)).await;
    assert!(refused.is_err(), "a payout names a checkpoint the vault never accepted");
}

/// A start from a daily snapshot takes a fallback checkpoint after the snapshot's checkpoint that names the log's start as
/// its parent, as a history from the log's start does. The fallback checkpoint goes beside the snapshot's checkpoint
/// only where the snapshot carries one signer for its checkpoints, so that each link it goes beside is its own signer's.
#[tokio::test]
async fn a_signer_history_from_a_snapshot_takes_a_fallback_checkpoint_over_the_logs_start() {
    use super::fixture::{accepted, checkpoint_parent};
    use super::gaps::with_checkpoints_naming;
    let mut fixture = Fixture::new("audit-history-snapshot-fallback");
    with_checkpoints_naming(&mut fixture, &[CheckpointParent::default()]);
    let checkpoints: Vec<Checkpoint> = fixture
        .entries
        .iter()
        .filter_map(|entry| match entry {
            LogEntry::Checkpoint(checkpoint) => Some(checkpoint.clone()),
            _ => None,
        })
        .collect();
    let (first, snapshot, fallback) = (&checkpoints[0], &checkpoints[1], &checkpoints[2]);
    assert_eq!(fallback.parent, Some(CheckpointParent::default()), "the fallback goes on from the log's start");
    assert_eq!(fallback.signer, snapshot.signer, "one key signs the snapshot's checkpoint and the fallback");
    fixture.chain.at.state.checkpoint = Some((fallback.seq, fallback.root.clone()));
    let lifecycle = fixture.chain.at.lifecycle.as_mut().unwrap();
    (lifecycle.checkpoint_seq, lifecycle.checkpoint_root) = (Some(fallback.seq), Some(fallback.root.clone()));
    fixture.chain.accepted.lock().unwrap().insert(fallback.seq, accepted(fallback, 2));
    let (chain, at, domain) = (&fixture.chain, &fixture.chain.at, fixture.domain);
    let (anchor, from) = (checkpoint_parent(fallback), checkpoint_parent(snapshot));
    let roots = [(snapshot.seq, snapshot.root.parse().unwrap())].into();
    let one_signer = Prior { signers: BTreeSet::from([snapshot.signer.parse().unwrap()]), roots };
    let payouts = || (BTreeSet::from([1, 2]), BTreeSet::new());
    let walked = accepted_history(chain, at, domain, (anchor, from, &one_signer), &checkpoints[2..], payouts()).await;
    walked.expect("the fallback checkpoint goes beside the snapshot's");

    let signers = [first.signer.parse().unwrap(), snapshot.signer.parse().unwrap()];
    let two_signers = Prior { signers: BTreeSet::from(signers), ..one_signer.clone() };
    let refused = accepted_history(chain, at, domain, (anchor, from, &two_signers), &checkpoints[2..], payouts()).await;
    let refused = format!("{:#}", refused.expect_err("a link before the snapshot has another signer"));
    assert!(refused.contains("breaks the signed parent chain"), "{refused}");
}
