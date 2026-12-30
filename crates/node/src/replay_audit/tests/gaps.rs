//! A custody audit of a log that lacks commands a range published on chain holds: the vault's record of a checkpoint
//! the log lacks stands in the chain of signed parents and holds the root the gap's edge proves, a payment may be
//! signed against that checkpoint, an anchor whose entry the log lacks stands where the commands taken from chain
//! end at its root, and a checkpoint after the anchor may name the one a gap's edge proved as its parent.

use super::fixture::{Fixture, append_command, checkpoint, seal, seal_modes, write_file};
use super::*;
use crate::availability::published::{Origin, Published};
use crate::log::CommandEntry;

/// The commands of `entries` at seqs `first` through `last`, as a range published for the checkpoint at `last` holds
/// them.
pub(super) fn published(entries: &[LogEntry], first: u64, last: u64) -> Published {
    let commands: Vec<CommandEntry> = entries
        .iter()
        .filter_map(|entry| match entry {
            LogEntry::Command(command) if (first..=last).contains(&command.sequenced.seq) => Some(command.clone()),
            _ => None,
        })
        .collect();
    let origin = Origin { seq: last, posted_at: 1, points: B256::repeat_byte(1) };
    Published { first_seq: first, entries: commands, origin, challenge: 1 }
}

/// The seq an entry of a log stands at, the command's before it for the entries after a command.
fn seqs(entries: &[LogEntry]) -> Vec<u64> {
    let mut seq = 0;
    entries
        .iter()
        .map(|entry| {
            if let LogEntry::Command(command) = entry {
                seq = command.sequenced.seq;
            }
            seq
        })
        .collect()
}

/// `entries` without anything at the seqs `first` through `last`.
pub(super) fn without(entries: &[LogEntry], (first, last): (u64, u64)) -> Vec<LogEntry> {
    let at = seqs(entries);
    entries.iter().zip(at).filter(|(_, seq)| !(first..=last).contains(seq)).map(|(entry, _)| entry.clone()).collect()
}

/// The fixture's first checkpoint, at seq 4, and the payout against it are withheld with the commands at seqs 3 and 4;
/// the payout is logged again after the anchor. The audit takes the commands from the range, the vault's record of
/// the checkpoint stands for its entry, and the payout against it is accepted; with no range, or a vault record of
/// another root, the audit refuses the log.
#[tokio::test]
async fn a_custody_audit_takes_a_withheld_checkpoint_from_the_vaults_record() {
    for seals in seal_modes() {
        let fixture = Fixture::new("audit-gap-checkpoint");
        let first = fixture.first();
        let payout = fixture
            .entries
            .iter()
            .find(|entry| matches!(entry, LogEntry::Withdrawal(withdrawal) if withdrawal.authorization.as_ref().is_some_and(|auth| auth.checkpoint_seq == first.seq)))
            .cloned()
            .expect("the payout against the first checkpoint");
        let mut gapped = without(&fixture.entries, (3, first.seq));
        gapped.push(payout);
        write_file(&fixture.path, &gapped);
        let range = published(&fixture.entries, 3, first.seq);
        let trusted = (fixture.signer(), &Identities::new());
        let replayed = replay_with_chain_expecting(
            &fixture.path,
            &fixture.chain,
            fixture.domain,
            trusted,
            (seals, vec![range.clone()]),
        )
        .await
        .expect("the audit takes the range");
        assert_eq!(replayed.gaps.len(), 1);
        assert_eq!((replayed.gaps[0].first, replayed.gaps[0].last), (3, first.seq));
        assert_eq!(replayed.gaps[0].checkpoints, [first.seq], "the edge proved the withheld checkpoint");
        let alone =
            replay_with_chain_expecting(&fixture.path, &fixture.chain, fixture.domain, trusted, (seals, Vec::new()));
        assert!(alone.await.is_err(), "the log alone lacks the range's commands");
        fixture.chain.accepted.lock().unwrap().get_mut(&first.seq).unwrap().root = format!("{}", B256::repeat_byte(7));
        let refused =
            replay_with_chain_expecting(&fixture.path, &fixture.chain, fixture.domain, trusted, (seals, vec![range]))
                .await
                .err()
                .expect("refused");
        assert!(format!("{refused:#}").contains("the vault accepted none there with root"), "{refused:#}");
    }
}

/// A log that ends at the fixture's first checkpoint, whose last command the vault's anchor, at seq 5, covers: the
/// audit takes that command from the range after the log's end, stands the anchor at the root it ends at, and names the
/// anchor's missing entry on the gap.
#[tokio::test]
async fn a_custody_audit_takes_an_anchor_the_log_lacks_where_the_range_ends() {
    let fixture = Fixture::new("audit-gap-anchor");
    let anchor = fixture.parent();
    write_file(&fixture.path, &without(&fixture.entries, (anchor.seq, anchor.seq)));
    let range = published(&fixture.entries, anchor.seq, anchor.seq);
    let trusted = (fixture.signer(), &Identities::new());
    let fill = (SealChecks::RunEnds, vec![range]);
    let replayed = replay_with_chain_expecting(&fixture.path, &fixture.chain, fixture.domain, trusted, fill).await;
    let mut replayed = replayed.expect("the anchor stands where the range ends at its root");
    assert_eq!(replayed.engine.last_seq(), Some(anchor.seq));
    assert_eq!(B256::from(replayed.engine.state_root()), anchor.root);
    assert_eq!(replayed.gaps[0].checkpoints, [anchor.seq], "the gap names the anchor's missing entry");
    super::gaps_anchor::held_to_the_store(&fixture, &replayed.proved, (anchor.seq, anchor.root)).await;
}

/// With the vault's anchor at the fixture's first checkpoint, a checkpoint after it that names as its parent the
/// second, which the log lacks with its command: the audit takes the command from the range, and the edge's proven
/// checkpoint is the parent the later one continues.
#[tokio::test]
async fn a_checkpoint_after_the_anchor_continues_the_one_a_gaps_edge_proved() {
    let mut fixture = Fixture::new("audit-gap-parent");
    let first = fixture.first();
    let mut engine = crate::sequencer::replay_path_with_authorities(
        &fixture.path,
        fixture.domain,
        (fixture.signer(), &Default::default()),
        fixture.parent(),
        fixture.history(),
        SealChecks::RunEnds,
    )
    .unwrap()
    .engine;
    let second = fixture.parent();
    append_command(&mut fixture.entries, &mut engine, Command::Tick);
    let third = checkpoint(&mut engine, &fixture.current, fixture.domain, second);
    fixture.entries.push(LogEntry::Checkpoint(third));
    let (old, current) = (fixture.old.clone(), fixture.current.clone());
    seal(&mut fixture.entries, fixture.domain, |seq| if seq <= first.seq { &old } else { &current });
    // The vault's anchor is the first checkpoint.
    fixture.chain.at.state.checkpoint = Some((first.seq, first.root.clone()));
    let lifecycle = fixture.chain.at.lifecycle.as_mut().unwrap();
    (lifecycle.checkpoint_seq, lifecycle.checkpoint_root) = (Some(first.seq), Some(first.root.clone()));
    fixture.chain.accepted.lock().unwrap().remove(&second.seq);
    write_file(&fixture.path, &without(&fixture.entries, (second.seq, second.seq)));
    let range = published(&fixture.entries, second.seq, second.seq);
    let trusted = (fixture.signer(), &Identities::new());
    let replayed = replay_with_chain_expecting(
        &fixture.path,
        &fixture.chain,
        fixture.domain,
        trusted,
        (SealChecks::RunEnds, vec![range]),
    )
    .await
    .expect("the later checkpoint continues the proven one");
    assert_eq!(replayed.gaps[0].checkpoints, [second.seq]);
}

/// A vault that holds another root for the checkpoint the log lacks than the one the gap's commands reach, which the
/// later checkpoint names as its parent's: the audit refuses the root the gap's edge proved.
#[tokio::test]
async fn a_custody_audit_refuses_a_proven_root_the_vault_holds_another_of() {
    let mut fixture = Fixture::new("audit-gap-false-root");
    let first = fixture.first();
    let false_root = B256::repeat_byte(7);
    fixture.chain.accepted.lock().unwrap().get_mut(&first.seq).unwrap().root = format!("{false_root}");
    let parent = CheckpointParent { has_checkpoint: true, seq: first.seq, root: false_root };
    let (domain, current) = (fixture.domain, fixture.current.clone());
    for entry in &mut fixture.entries {
        if let LogEntry::Checkpoint(cp) = entry
            && cp.seq != first.seq
        {
            cp.parent = Some(parent);
            let root = cp.root.parse::<B256>().unwrap();
            (cp.signature, cp.pq_signature) =
                current.sign_checkpoint_v2(domain.chain_id, &domain.vault.0, cp.seq, &root.0, parent).unwrap().fields();
        }
    }
    write_file(&fixture.path, &without(&fixture.entries, (3, first.seq)));
    let range = published(&fixture.entries, 3, first.seq);
    let trusted = (fixture.signer(), &Identities::new());
    let fill = (SealChecks::RunEnds, vec![range]);
    let refused = replay_with_chain_expecting(&fixture.path, &fixture.chain, domain, trusted, fill).await;
    let refused = refused.err().expect("refused");
    assert!(format!("{refused:#}").contains("and the vault's has"), "{refused:#}");
}

/// Two consecutive checkpoints the log lacks, at seqs 4 and 5, with their commands, and a payout logged after the anchor
/// against the earlier, which no later checkpoint names as its parent: the vault's record of it stands for its entry, so
/// the payout is accepted.
#[tokio::test]
async fn a_custody_audit_takes_a_lacking_checkpoint_a_payout_names_from_the_vaults_record() {
    let mut fixture = Fixture::new("audit-gap-payout-named");
    let first = fixture.first();
    let payout = fixture
        .entries
        .iter()
        .find(|entry| matches!(entry, LogEntry::Withdrawal(withdrawal) if withdrawal.authorization.as_ref().is_some_and(|auth| auth.checkpoint_seq == first.seq)))
        .cloned()
        .expect("the payout against the first checkpoint");
    let mut engine = crate::sequencer::replay_path_with_authorities(
        &fixture.path,
        fixture.domain,
        (fixture.signer(), &Default::default()),
        fixture.parent(),
        fixture.history(),
        SealChecks::RunEnds,
    )
    .unwrap()
    .engine;
    let second = fixture.parent();
    append_command(&mut fixture.entries, &mut engine, Command::Tick);
    let third = checkpoint(&mut engine, &fixture.current, fixture.domain, second);
    fixture.entries.push(LogEntry::Checkpoint(third.clone()));
    let (old, current) = (fixture.old.clone(), fixture.current.clone());
    seal(&mut fixture.entries, fixture.domain, |seq| if seq <= first.seq { &old } else { &current });
    // The vault's anchor is the third checkpoint.
    fixture.chain.at.state.checkpoint = Some((third.seq, third.root.clone()));
    let lifecycle = fixture.chain.at.lifecycle.as_mut().unwrap();
    (lifecycle.checkpoint_seq, lifecycle.checkpoint_root) = (Some(third.seq), Some(third.root.clone()));
    fixture.chain.accepted.lock().unwrap().insert(third.seq, super::fixture::accepted(&third, 2));
    let mut gapped = without(&fixture.entries, (3, second.seq));
    gapped.push(payout);
    write_file(&fixture.path, &gapped);
    let ranges = vec![published(&fixture.entries, 3, first.seq), published(&fixture.entries, second.seq, second.seq)];
    let trusted = (fixture.signer(), &Identities::new());
    let replayed = replay_with_chain_expecting(
        &fixture.path,
        &fixture.chain,
        fixture.domain,
        trusted,
        (SealChecks::RunEnds, ranges),
    )
    .await
    .expect("the payout against the lacking checkpoint is accepted");
    let proven: Vec<u64> = replayed.gaps.iter().flat_map(|gap| gap.checkpoints.clone()).collect();
    assert_eq!(proven, [first.seq, second.seq]);
}

/// Two consecutive checkpoints the log lacks, at seqs 4 and 5, with their commands, the later named by the vault's anchor
/// as its parent and the earlier by nothing: the custody checks hold the earlier to the store's record, as they hold a
/// checkpoint entry, refusing another root, prefix, stamp or inputs digest and taking the replay's.
#[tokio::test]
async fn the_custody_checks_hold_every_proven_checkpoint_to_the_stores_record() {
    let mut fixture = Fixture::new("audit-gap-proved-stored");
    let first = fixture.first();
    let mut engine = crate::sequencer::replay_path_with_authorities(
        &fixture.path,
        fixture.domain,
        (fixture.signer(), &Default::default()),
        fixture.parent(),
        fixture.history(),
        SealChecks::RunEnds,
    )
    .unwrap()
    .engine;
    let second = fixture.parent();
    append_command(&mut fixture.entries, &mut engine, Command::Tick);
    let third = checkpoint(&mut engine, &fixture.current, fixture.domain, second);
    fixture.entries.push(LogEntry::Checkpoint(third.clone()));
    let (old, current) = (fixture.old.clone(), fixture.current.clone());
    seal(&mut fixture.entries, fixture.domain, |seq| if seq <= first.seq { &old } else { &current });
    fixture.chain.at.state.checkpoint = Some((third.seq, third.root.clone()));
    let lifecycle = fixture.chain.at.lifecycle.as_mut().unwrap();
    (lifecycle.checkpoint_seq, lifecycle.checkpoint_root) = (Some(third.seq), Some(third.root.clone()));
    fixture.chain.accepted.lock().unwrap().insert(third.seq, super::fixture::accepted(&third, 2));
    write_file(&fixture.path, &without(&fixture.entries, (3, second.seq)));
    let ranges = vec![published(&fixture.entries, 3, first.seq), published(&fixture.entries, second.seq, second.seq)];
    let trusted = (fixture.signer(), &Identities::new());
    let fill = (SealChecks::RunEnds, ranges);
    let replayed = replay_with_chain_expecting(&fixture.path, &fixture.chain, fixture.domain, trusted, fill).await;
    let proved = replayed.expect("the log replays through its gaps").proved;
    let earlier = *proved.iter().find(|proved| proved.seq == first.seq).expect("the earlier checkpoint is proven");
    assert_eq!(earlier.root, first.root.parse::<B256>().unwrap());
    let record = |root: B256| crate::checkpoints::store::StoredCheckpoint {
        root: root.0.into(),
        prefix: earlier.prefix.0.into(),
        stamp: earlier.stamp,
        signer: alloy::primitives::Address::from(fixture.old.address()),
        ..crate::checkpoints::store::StoredCheckpoint::absent()
    };
    fixture.chain.stored.lock().unwrap().insert(first.seq, record(B256::repeat_byte(7)));
    let refused =
        crate::replay_audit::stored::check(&fixture.path, &fixture.chain, &proved).await.expect_err("another root");
    assert!(format!("{refused:#}").contains("which a gap's edge proved, has root"), "{refused:#}");
    let other = [
        (
            "prefix",
            crate::checkpoints::store::StoredCheckpoint {
                prefix: B256::repeat_byte(6).0.into(),
                ..record(earlier.root)
            },
        ),
        ("stamp", crate::checkpoints::store::StoredCheckpoint { stamp: earlier.stamp + 1, ..record(earlier.root) }),
        (
            "inputs",
            crate::checkpoints::store::StoredCheckpoint {
                inputs: B256::repeat_byte(1).0.into(),
                ..record(earlier.root)
            },
        ),
    ];
    for (field, stored) in other {
        fixture.chain.stored.lock().unwrap().insert(first.seq, stored);
        let refused =
            crate::replay_audit::stored::check(&fixture.path, &fixture.chain, &proved).await.expect_err(field);
        assert!(format!("{refused:#}").contains(&format!("proved, has {field}")), "{refused:#}");
    }
    fixture.chain.stored.lock().unwrap().insert(first.seq, record(earlier.root));
    let report =
        crate::replay_audit::stored::check(&fixture.path, &fixture.chain, &proved).await.expect("the store's record");
    assert!(report.matched >= 1, "the proven checkpoint matches: {report:?}");
    // The custody checks `engine replay` runs pass the proven checkpoints on to the store's check.
    let key = fixture.current.pq_public_key().clone();
    let held = (fixture.signer(), key);
    let checks = custody_checks(&fixture.path, &fixture.chain, fixture.domain, held, (&[], &proved)).await.unwrap();
    assert_eq!(checks.stored, Some(report), "the custody checks hold the proven checkpoints to the store");
}

/// A checkpoint the log lacks whose record in the vault's checkpoint store names another cumulative command prefix
/// than the gap's commands reach is refused.
#[tokio::test]
async fn a_custody_audit_refuses_a_lacking_checkpoint_the_store_records_another_prefix_for() {
    let fixture = Fixture::new("audit-gap-prefix");
    let first = fixture.first();
    let record = crate::checkpoints::store::StoredCheckpoint {
        root: first.root.parse().unwrap(),
        prefix: B256::repeat_byte(5),
        signer: alloy::primitives::Address::from(fixture.old.address()),
        ..crate::checkpoints::store::StoredCheckpoint::absent()
    };
    fixture.chain.stored.lock().unwrap().insert(first.seq, record);
    write_file(&fixture.path, &without(&fixture.entries, (3, first.seq)));
    let range = published(&fixture.entries, 3, first.seq);
    let trusted = (fixture.signer(), &Identities::new());
    let fill = (SealChecks::RunEnds, vec![range]);
    let refused = replay_with_chain_expecting(&fixture.path, &fixture.chain, fixture.domain, trusted, fill).await;
    let refused = refused.err().expect("refused");
    assert!(format!("{refused:#}").contains("has prefix"), "{refused:#}");
}

/// With the vault's anchor at the fixture's first checkpoint, a gap proves the second, which the log lacks; a third
/// checkpoint continues it, and a fourth, which names the second too, replaces the third as the node does once the
/// vault refused it for good: the audit takes the proven checkpoint as the fourth's parent.
#[tokio::test]
async fn a_replacement_checkpoint_may_name_the_one_a_gaps_edge_proved() {
    let mut fixture = Fixture::new("audit-gap-supersede");
    let first = fixture.first();
    let mut engine = crate::sequencer::replay_path_with_authorities(
        &fixture.path,
        fixture.domain,
        (fixture.signer(), &Default::default()),
        fixture.parent(),
        fixture.history(),
        SealChecks::RunEnds,
    )
    .unwrap()
    .engine;
    let second = fixture.parent();
    for _ in 0..2 {
        append_command(&mut fixture.entries, &mut engine, Command::Tick);
        let next = checkpoint(&mut engine, &fixture.current, fixture.domain, second);
        fixture.entries.push(LogEntry::Checkpoint(next));
    }
    let (old, current) = (fixture.old.clone(), fixture.current.clone());
    seal(&mut fixture.entries, fixture.domain, |seq| if seq <= first.seq { &old } else { &current });
    fixture.chain.at.state.checkpoint = Some((first.seq, first.root.clone()));
    let lifecycle = fixture.chain.at.lifecycle.as_mut().unwrap();
    (lifecycle.checkpoint_seq, lifecycle.checkpoint_root) = (Some(first.seq), Some(first.root.clone()));
    fixture.chain.accepted.lock().unwrap().remove(&second.seq);
    write_file(&fixture.path, &without(&fixture.entries, (second.seq, second.seq)));
    let range = published(&fixture.entries, second.seq, second.seq);
    let trusted = (fixture.signer(), &Identities::new());
    let fill = (SealChecks::RunEnds, vec![range]);
    let replayed = replay_with_chain_expecting(&fixture.path, &fixture.chain, fixture.domain, trusted, fill).await;
    assert_eq!(replayed.expect("the replacement names the proven checkpoint").gaps[0].checkpoints, [second.seq]);
}

/// The fixture's log, replayed through its last checkpoint, with each parent of `parents` named in turn by a checkpoint
/// over a new tick, and its seals.
pub(super) fn with_checkpoints_naming(fixture: &mut Fixture, parents: &[CheckpointParent]) {
    let mut engine = crate::sequencer::replay_path_with_authorities(
        &fixture.path,
        fixture.domain,
        (fixture.signer(), &Default::default()),
        fixture.parent(),
        fixture.history(),
        SealChecks::RunEnds,
    )
    .unwrap()
    .engine;
    for parent in parents {
        append_command(&mut fixture.entries, &mut engine, Command::Tick);
        let next = checkpoint(&mut engine, &fixture.current, fixture.domain, *parent);
        fixture.entries.push(LogEntry::Checkpoint(next));
    }
    let (old, current, first) = (fixture.old.clone(), fixture.current.clone(), fixture.first().seq);
    seal(&mut fixture.entries, fixture.domain, |seq| if seq <= first { &old } else { &current });
}

/// A replacement may name a proven checkpoint only where the whole log would hold it outstanding: one a gap's edge
/// proved before the vault's anchor is refused, and so is one a replacement over the anchor has superseded.
#[tokio::test]
async fn a_replacement_names_a_proven_checkpoint_only_while_it_is_outstanding() {
    // The anchor is the second checkpoint, and the gap proves the first, before it.
    let mut fixture = Fixture::new("audit-gap-before-anchor");
    let first = fixture.first();
    let earlier = CheckpointParent { has_checkpoint: true, seq: first.seq, root: first.root.parse().unwrap() };
    with_checkpoints_naming(&mut fixture, &[earlier]);
    write_file(&fixture.path, &without(&fixture.entries, (3, first.seq)));
    let trusted = (fixture.signer(), &Identities::new());
    let fill = (SealChecks::RunEnds, vec![published(&fixture.entries, 3, first.seq)]);
    let refused = replay_with_chain_expecting(&fixture.path, &fixture.chain, fixture.domain, trusted, fill).await;
    let refused = format!("{:#}", refused.err().expect("a parent proven before the anchor"));
    assert!(refused.contains("divergent signed parent"), "{refused}");

    // The anchor is the first checkpoint, and the gap proves the second, which a replacement over the anchor supersedes.
    let mut fixture = Fixture::new("audit-gap-superseded");
    let first = fixture.first();
    let second = fixture.parent();
    let anchor = CheckpointParent { has_checkpoint: true, seq: first.seq, root: first.root.parse().unwrap() };
    with_checkpoints_naming(&mut fixture, &[anchor, second]);
    fixture.chain.at.state.checkpoint = Some((first.seq, first.root.clone()));
    let lifecycle = fixture.chain.at.lifecycle.as_mut().unwrap();
    (lifecycle.checkpoint_seq, lifecycle.checkpoint_root) = (Some(first.seq), Some(first.root.clone()));
    fixture.chain.accepted.lock().unwrap().remove(&second.seq);
    write_file(&fixture.path, &without(&fixture.entries, (second.seq, second.seq)));
    let trusted = (fixture.signer(), &Identities::new());
    let fill = (SealChecks::RunEnds, vec![published(&fixture.entries, second.seq, second.seq)]);
    let refused = replay_with_chain_expecting(&fixture.path, &fixture.chain, fixture.domain, trusted, fill).await;
    let refused = format!("{:#}", refused.err().expect("a superseded proven parent"));
    assert!(refused.contains("divergent signed parent"), "{refused}");
}

/// The vault anchor a gap ends the log at, and a proven checkpoint, are held to the checkpoint store's prefix and
/// stamp: another prefix is refused, the right prefix with another stamp is refused, and both right pass.
#[tokio::test]
async fn a_lacking_checkpoint_is_held_to_the_stores_prefix_and_stamp() {
    let fixture = Fixture::new("audit-gap-record");
    let anchor = fixture.parent();
    write_file(&fixture.path, &without(&fixture.entries, (anchor.seq, anchor.seq)));
    let identities = Identities::new();
    let audit = |stored: Option<(B256, u64)>| {
        let record = stored.map(|(prefix, stamp)| crate::checkpoints::store::StoredCheckpoint {
            root: anchor.root.0.into(),
            prefix,
            stamp,
            signer: alloy::primitives::Address::from(fixture.current.address()),
            ..crate::checkpoints::store::StoredCheckpoint::absent()
        });
        let mut held = fixture.chain.stored.lock().unwrap();
        held.clear();
        held.extend(record.map(|record| (anchor.seq, record)));
        drop(held);
        let range = published(&fixture.entries, anchor.seq, anchor.seq);
        let trusted = (fixture.signer(), &identities);
        replay_with_chain_expecting(
            &fixture.path,
            &fixture.chain,
            fixture.domain,
            trusted,
            (SealChecks::RunEnds, vec![range]),
        )
    };
    let wrong = format!("{:#}", audit(Some((B256::repeat_byte(5), 1))).await.err().expect("another prefix"));
    let prefix: B256 = wrong.rsplit("the replay's is ").next().unwrap().trim().parse().expect("the replay's prefix");
    let wrong = format!("{:#}", audit(Some((prefix, 1))).await.err().expect("another stamp"));
    assert!(wrong.contains("has stamp 1"), "{wrong}");
    let stamp: u64 = wrong.rsplit("its command's is ").next().unwrap().trim().parse().expect("the command's stamp");
    audit(Some((prefix, stamp))).await.expect("the store's prefix and stamp");
}

/// The custody checks' scan reads a log directory that lacks a listed segment between two it holds, which the replay
/// before refused unless a range filled it.
#[test]
fn the_custody_scan_passes_over_a_withheld_segment() {
    let fixture = Fixture::new("audit-scan-withheld");
    let dir = scratch_dir("audit-scan-withheld-dir");
    let mut writer =
        SegmentedLog::open(&dir, |_| Ok(())).unwrap().into_writer(2, watch::channel(Manifest::default()).0).unwrap();
    for entry in &fixture.entries {
        writer.append(entry).unwrap();
    }
    writer.sync().unwrap();
    drop(writer);
    let listed = crate::log::list_segments(&dir).unwrap();
    std::fs::remove_file(&listed[1].1).unwrap();
    let scanned =
        crate::replay_audit::pq::scan(&dir, |entry| Ok(matches!(entry, LogEntry::Checkpoint(_)).then_some(())))
            .unwrap();
    assert!(!scanned.is_empty(), "the checkpoints in the segments here");
}
