//! A custody audit of a log beside a checkpoint store with an interval cap: a checkpoint covering exactly the cap over
//! the anchor is a fallback link beside the main chain, and supersedes no checkpoint a gap's edge proved on it.

use super::fixture::{Fixture, write_file};
use super::gaps::{published, with_checkpoints_naming, without};
use super::*;

/// With the vault's anchor at the fixture's first checkpoint, a gap proves the second, which the log lacks. A third,
/// over the anchor, covers exactly the store's cap, as a fallback link does, and a fourth goes on from the second: the
/// audit takes the fourth over the proven checkpoint, and both outstanding checkpoints for a recovery to sort.
#[tokio::test]
async fn a_fallback_link_supersedes_no_proven_checkpoint() {
    let mut fixture = Fixture::new("audit-gap-fallback");
    let first = fixture.first();
    let second = fixture.parent();
    let anchor = CheckpointParent { has_checkpoint: true, seq: first.seq, root: first.root.parse().unwrap() };
    with_checkpoints_naming(&mut fixture, &[anchor, second]);
    let (third, fourth) = (second.seq + 1, second.seq + 2);
    fixture.chain.at.state.checkpoint = Some((first.seq, first.root.clone()));
    let lifecycle = fixture.chain.at.lifecycle.as_mut().unwrap();
    (lifecycle.checkpoint_seq, lifecycle.checkpoint_root) = (Some(first.seq), Some(first.root.clone()));
    fixture.chain.accepted.lock().unwrap().remove(&second.seq);
    fixture.chain.max_interval = Some(third - first.seq);
    write_file(&fixture.path, &without(&fixture.entries, (second.seq, second.seq)));
    let trusted = (fixture.signer(), &Identities::new());
    let fill = (SealChecks::RunEnds, vec![published(&fixture.entries, second.seq, second.seq)]);
    let replayed = replay_with_chain_expecting(&fixture.path, &fixture.chain, fixture.domain, trusted, fill).await;
    let replayed = replayed.expect("the fourth checkpoint goes on from the proven one");
    assert_eq!(replayed.gaps[0].checkpoints, [second.seq], "the gap's edge proves the second");
    let outstanding: Vec<u64> = replayed.recovery_work.iter().map(|work| work.checkpoint.seq).collect();
    assert_eq!(outstanding, [third, fourth], "the fallback link and the main checkpoint");
}

/// A signer history read through the vault walks a log that interleaves a fallback link over the first checkpoint with
/// the main chain over the second, as a posting outage leaves it, to a main-chain anchor past both: the fallback link
/// leaves the second checkpoint in the chain, and the main link after it extends the second.
#[tokio::test]
async fn a_signer_history_walks_interleaved_main_and_fallback_chains() {
    use super::fixture::{accepted, checkpoint_parent};
    let mut fixture = Fixture::new("audit-history-interleaved");
    let (first, second) = (fixture.first(), fixture.parent());
    with_checkpoints_naming(&mut fixture, &[checkpoint_parent(&first), second]);
    let checkpoints: Vec<Checkpoint> = fixture
        .entries
        .iter()
        .filter_map(|entry| match entry {
            LogEntry::Checkpoint(checkpoint) => Some(checkpoint.clone()),
            _ => None,
        })
        .collect();
    let main = checkpoints.last().unwrap().clone();
    assert_eq!(main.parent, Some(second), "the last goes on from the second, past the fallback link over the first");
    fixture.chain.at.state.checkpoint = Some((main.seq, main.root.clone()));
    let lifecycle = fixture.chain.at.lifecycle.as_mut().unwrap();
    (lifecycle.checkpoint_seq, lifecycle.checkpoint_root) = (Some(main.seq), Some(main.root.clone()));
    fixture.chain.accepted.lock().unwrap().insert(main.seq, accepted(&main, 2));
    let none = crate::checkpoints::Prior::default();
    let start = (checkpoint_parent(&main), CheckpointParent::default(), &none);
    let (chain, at, domain) = (&fixture.chain, &fixture.chain.at, fixture.domain);
    let history = crate::checkpoints::accepted_history(
        chain,
        at,
        domain,
        start,
        &checkpoints,
        (BTreeSet::from([1, 2]), BTreeSet::new()),
    );
    history.await.expect("both chains walk to the vault's anchor");
}
