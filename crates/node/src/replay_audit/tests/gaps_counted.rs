//! A checkpoint a gap's edge proved on a log that counts its inputs: the replay takes the inputs digest the engine holds
//! there, which is not zero once the counters are recorded, with the counters behind it, and the custody check holds
//! the vault's record to that digest, refusing one of zero.

use alloy::primitives::Address;
use engine_core::types::AccountId;

use super::fixture::{Fixture, write_file};
use super::gaps::published;
use super::*;
use crate::checkpoints::store::StoredCheckpoint;
use crate::log::{CheckpointDomain, Offset, offset_of};
use crate::standby::Follower;
use crate::tee::EnclaveKey;
use crate::test_support::{SEGMENT_COMMANDS, TestSequencer, log_entries};

/// The test sequencer's domain.
const DOMAIN: CheckpointDomain = CheckpointDomain { chain_id: 31_337, vault: AccountId([0; 20]) };

#[tokio::test]
async fn a_checkpoint_a_gaps_edge_proved_on_a_counted_log_is_held_to_the_digest_the_replay_took() {
    let operator = scratch_dir("audit-gap-counted-operator");
    let node = TestSequencer::start(&operator, 1024);
    let (_, before, lacked) = node.count_moving_inputs().await;
    node.stop().await;
    let entries = log_entries(&operator);
    // The digest a whole replay of the log holds at the second checkpoint's entry.
    let signer = AccountId(EnclaveKey::test_key().address());
    let whole = Follower::open(&operator, SEGMENT_COMMANDS, DOMAIN, signer, [signer].into(), None, |_| {}).unwrap();
    let digest = whole.replica().inputs_at(lacked).expect("the digest at the checkpoint entry");
    assert!(!digest.is_zero(), "the counters are recorded, so the digest is not zero");
    // The vault's counter has counted the first deposit by the lacked checkpoint, and the second right after it, so
    // its counters differ from the next checkpoint's.
    let counters = whole.replica().counters_at(lacked).expect("the counters at the checkpoint entry");
    assert_eq!(counters[0].count, 1);
    let later = checkpoint_after(&entries, lacked);
    assert_eq!(whole.replica().counters_at(later).expect("the next checkpoint's counters")[0].count, 2);
    drop(whole);
    let tip = entries.iter().rev().find_map(|entry| match entry {
        LogEntry::Command(command) => Some(command.sequenced.seq),
        _ => None,
    });
    assert!(tip > Some(lacked), "a command follows the lacked checkpoint, whose seal proves it");

    // The log holds its entries through the first checkpoint's, then withholds those through the second checkpoint's
    // seq, which a range published on chain holds the commands of.
    let through = entries
        .iter()
        .position(|entry| matches!(entry, LogEntry::Checkpoint(cp) if cp.seq == before))
        .expect("the first checkpoint's entry");
    let mut previous: Option<Offset> = None;
    let after: Vec<LogEntry> = entries
        .iter()
        .filter(|entry| {
            let offset = offset_of(previous, entry).unwrap();
            previous = Some(offset);
            offset.seq > lacked
        })
        .cloned()
        .collect();
    let gapped: Vec<LogEntry> = entries[..=through].iter().cloned().chain(after).collect();
    let dir = scratch_dir("audit-gap-counted");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("log.jsonl");
    write_file(&path, &gapped);
    let range = published(&entries, before + 1, lacked);
    let ids = Identities::new();
    let replayed = crate::sequencer::replay::replay_path_filling(
        &path,
        Some(DOMAIN),
        Some(signer),
        SealChecks::RunEnds,
        &ids,
        vec![range],
    )
    .expect("the replay takes the range");
    assert_eq!(replayed.gaps[0].checkpoints, [lacked], "the edge proved the withheld checkpoint");
    let proved = *replayed.proved.iter().find(|proved| proved.seq == lacked).expect("proved");
    assert_eq!(proved.inputs, digest, "the digest a whole replay holds there");
    assert_eq!(proved.counters, counters, "and the counters behind it, which move after the lacked checkpoint");

    // The vault's record of it: refused with a digest of zero, and matched with the one the replay took.
    let mut chain = Fixture::new("audit-gap-counted-chain").chain;
    let root = proved.root.to_string();
    chain.at.state.checkpoint = Some((lacked, root.clone()));
    let lifecycle = chain.at.lifecycle.as_mut().expect("the fixture's lifecycle");
    (lifecycle.checkpoint_seq, lifecycle.checkpoint_root) = (Some(lacked), Some(root));
    let record = |inputs: B256| StoredCheckpoint {
        root: proved.root.0.into(),
        prefix: proved.prefix.0.into(),
        stamp: proved.stamp,
        inputs: inputs.0.into(),
        signer: Address::from(EnclaveKey::test_key().address()),
        ..StoredCheckpoint::absent()
    };
    chain.stored.lock().unwrap().insert(lacked, record(B256::ZERO));
    let refused = crate::replay_audit::stored::check(&path, &chain, &replayed.proved).await;
    let refused = format!("{:#}", refused.expect_err("a record whose digest is zero"));
    assert!(refused.contains("proved, has inputs"), "{refused}");
    chain.stored.lock().unwrap().insert(lacked, record(proved.inputs));
    let report = crate::replay_audit::stored::check(&path, &chain, &replayed.proved).await;
    assert!(report.expect("the record of the digest the replay took").matched >= 1);
}

/// The seq of the first checkpoint entry after `seq`.
fn checkpoint_after(entries: &[LogEntry], seq: u64) -> u64 {
    entries
        .iter()
        .find_map(|entry| match entry {
            LogEntry::Checkpoint(cp) if cp.seq > seq => Some(cp.seq),
            _ => None,
        })
        .expect("a checkpoint after the lacked one")
}
