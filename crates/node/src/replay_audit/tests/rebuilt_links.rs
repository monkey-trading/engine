//! The custody audit over a log that holds rebuilt interval links: the store's record at a seq where the log holds two
//! links, and the ML-DSA half of a link's checkpoint.

use super::fixture::{Fixture, write_file};
use super::*;
use crate::checkpoints::Work;
use crate::checkpoints::store::StoredCheckpoint;
use crate::log::{Assignment, Checkpoint, CheckpointV3, LinkEntry};
use crate::replay_audit::pq;

/// `checkpoint` as a rebuilt link, signing `v3`, logged after its commands.
fn link_of(checkpoint: &Checkpoint, v3: CheckpointV3, key: &crate::tee::EnclaveKey) -> LogEntry {
    let checkpoint = Checkpoint { v3: Some(v3), ..checkpoint.clone() };
    let work = Work::capture(checkpoint, Default::default(), &engine_core::Engine::new());
    LogEntry::Link(LinkEntry::sign(work, key).unwrap())
}

/// What a link at the fixture's newest checkpoint signs, in epoch `epoch` over `points`.
fn signing(prefix: B256, epoch: u64, points: B256) -> CheckpointV3 {
    CheckpointV3 {
        prefix,
        stamp: 5,
        inputs: B256::ZERO,
        epoch,
        assignment: Assignment::default(),
        seal_link: B256::ZERO,
        points,
    }
}

/// What the store keeps of `checkpoint` over `v3`, signed by the fixture's current key.
fn record(fixture: &Fixture, checkpoint: &Checkpoint, v3: &CheckpointV3) -> StoredCheckpoint {
    StoredCheckpoint {
        root: checkpoint.root.parse::<B256>().unwrap().0.into(),
        prefix: v3.prefix.0.into(),
        points: v3.points.0.into(),
        stamp: v3.stamp,
        epoch: v3.epoch,
        signer: alloy::primitives::Address::from(fixture.current.address()),
        ..StoredCheckpoint::absent()
    }
}

/// The fixture's newest checkpoint, and a log holding two links at its seq, as after a promotion: the outgoing key's
/// never posted, the promoted key's the vault took.
fn two_links(name: &str, rejected: CheckpointV3) -> (Fixture, Checkpoint, CheckpointV3) {
    let mut fixture = Fixture::new(name);
    let newest = fixture.parent().seq;
    let checkpoint = fixture
        .entries
        .iter()
        .rev()
        .find_map(|entry| match entry {
            LogEntry::Checkpoint(cp) if cp.seq == newest => Some(cp.clone()),
            _ => None,
        })
        .unwrap();
    let posted = signing(B256::repeat_byte(3), 2, B256::repeat_byte(8));
    let (old, current) = (fixture.old.clone(), fixture.current.clone());
    fixture.entries.push(link_of(&checkpoint, rejected, &old));
    fixture.entries.push(link_of(&checkpoint, posted, &current));
    write_file(&fixture.path, &fixture.entries);
    (fixture, checkpoint, posted)
}

/// Where the log holds two links at one seq, the store's record is to match one of them: the one it matches counts, the
/// other, which differs from the record, is no refusal while both sign the same root and prefix.
#[tokio::test]
async fn the_store_record_at_a_seq_of_two_links_matches_either() {
    let other = signing(B256::repeat_byte(3), 1, B256::repeat_byte(7));
    let (fixture, checkpoint, posted) = two_links("audit-links-two", other);
    let stored = record(&fixture, &checkpoint, &posted);
    fixture.chain.stored.lock().unwrap().insert(checkpoint.seq, stored);
    let report = crate::replay_audit::stored::check(&fixture.path, &fixture.chain, &[]).await.unwrap();
    assert_eq!((report.matched, report.unposted), (1, 0), "one seq, posted once");
}

/// Two links at one seq that sign another prefix refuse the check, and a record that matches neither is refused with
/// the first link's difference.
#[tokio::test]
async fn two_links_at_a_seq_must_sign_one_history_and_the_record_must_match_one() {
    let other_prefix = signing(B256::repeat_byte(4), 1, B256::repeat_byte(7));
    let (fixture, checkpoint, posted) = two_links("audit-links-history", other_prefix);
    let stored = record(&fixture, &checkpoint, &posted);
    fixture.chain.stored.lock().unwrap().insert(checkpoint.seq, stored);
    let refused = crate::replay_audit::stored::check(&fixture.path, &fixture.chain, &[]).await.unwrap_err();
    assert!(refused.to_string().contains("sign another root or prefix"), "{refused:#}");

    let same_prefix = signing(B256::repeat_byte(3), 1, B256::repeat_byte(7));
    let (fixture, checkpoint, posted) = two_links("audit-links-neither", same_prefix);
    let neither = StoredCheckpoint { stamp: posted.stamp + 1, ..record(&fixture, &checkpoint, &posted) };
    fixture.chain.stored.lock().unwrap().insert(checkpoint.seq, neither);
    let refused = crate::replay_audit::stored::check(&fixture.path, &fixture.chain, &[]).await.unwrap_err();
    assert!(refused.to_string().contains("stamp"), "{refused:#}");
}

/// A link carries its checkpoint's ML-DSA half as an entry does: the scan counts it, and refuses the log when the half
/// is stripped, naming the checkpoint.
#[tokio::test]
async fn the_ml_dsa_scan_checks_a_links_checkpoint() {
    let fixture = Fixture::new("audit-links-pq");
    let newest = fixture.parent().seq;
    let checkpoint = fixture
        .entries
        .iter()
        .rev()
        .find_map(|entry| match entry {
            LogEntry::Checkpoint(cp) if cp.seq == newest => Some(cp.clone()),
            _ => None,
        })
        .unwrap();
    let run = |entries: &[LogEntry]| {
        write_file(&fixture.path, entries);
        pq::check(&fixture.path, &fixture.chain, fixture.domain, (fixture.signer(), fixture.current.pq_public_key()))
    };
    let base = run(&fixture.entries).await.unwrap();
    let link = |checkpoint: &Checkpoint| {
        let work = Work::capture(checkpoint.clone(), Default::default(), &engine_core::Engine::new());
        LogEntry::Link(LinkEntry::sign(work, &fixture.current).unwrap())
    };
    let mut with = fixture.entries.clone();
    with.push(link(&checkpoint));
    let report = run(&with).await.unwrap();
    assert_eq!(report.verified, base.verified + 1, "the link's half verifies beside the entry's");

    let mut stripped = fixture.entries.clone();
    stripped.push(link(&Checkpoint { pq_signature: None, ..checkpoint.clone() }));
    let refused = run(&stripped).await.unwrap_err();
    assert!(
        refused.to_string().contains(&format!("the checkpoint at seq {newest} carries no ML-DSA half")),
        "{refused:#}"
    );
}
