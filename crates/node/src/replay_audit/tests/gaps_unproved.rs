//! A custody audit given ranges published on chain takes the vault's record of a checkpoint the log lacks only where the
//! replay reaches that checkpoint: at a gap's edge, or as the anchor.

use super::fixture::{Fixture, seal, write_file};
use super::gaps::published;
use super::*;

/// A log that never held the checkpoint entry at seq 4, its commands chained across that seq with no restart, and the
/// anchor naming the vault's posting there as its parent: with a range published on chain that the log holds, the
/// audit refuses the vault's record that no gap's edge proved, as it refuses the log given no range.
#[tokio::test]
async fn a_custody_audit_refuses_a_lacking_checkpoint_no_gaps_edge_proves() {
    let mut fixture = Fixture::new("audit-gap-unproved");
    let first = fixture.first();
    fixture.entries.retain(|entry| match entry {
        LogEntry::Checkpoint(cp) => cp.seq != first.seq,
        LogEntry::Withdrawal(withdrawal) => {
            withdrawal.authorization.as_ref().is_none_or(|auth| auth.checkpoint_seq != first.seq)
        }
        _ => true,
    });
    let (old, current) = (fixture.old.clone(), fixture.current.clone());
    seal(&mut fixture.entries, fixture.domain, |seq| if seq <= first.seq { &old } else { &current });
    write_file(&fixture.path, &fixture.entries);
    let trusted = (fixture.signer(), &Identities::new());
    let held = vec![published(&fixture.entries, 1, 2)];
    let refused = replay_with_chain_expecting(
        &fixture.path,
        &fixture.chain,
        fixture.domain,
        trusted,
        (SealChecks::RunEnds, held),
    );
    let refused = format!("{:#}", refused.await.err().expect("a lacking checkpoint no gap's edge proved"));
    assert!(refused.contains("no gap's edge proved"), "{refused}");
    let alone = (SealChecks::RunEnds, Vec::new());
    let alone = replay_with_chain_expecting(&fixture.path, &fixture.chain, fixture.domain, trusted, alone).await;
    assert!(alone.is_err(), "the log given no range is refused too");
}
