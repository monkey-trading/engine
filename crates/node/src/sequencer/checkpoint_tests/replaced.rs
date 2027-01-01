//! A superseded key's copy of a checkpoint the vault took from a later key at the same seq and root. A promoted key
//! that rebuilt a link the outgoing key logged and never posted leaves the outgoing key's copy in its log. A third
//! key's recovery passes that copy over, as it passes over a superseded key's checkpoint the vault never took. A line
//! at the seq with another root than the vault's record still refuses the replay.

use std::collections::BTreeMap;

use engine_core::types::AccountId;

use super::hold_back::Node;
use super::interval::{CAP, capped};
use super::rebuild::{rebuilt, withhold};
use super::*;
use crate::checkpoints::{AcceptedCheckpoint, SignerHistory};
use crate::log::{Checkpoint, CheckpointDomain, CheckpointParent, LogEntry, ReplayWorkers};
use crate::test_support::log_entries;

/// A third key's recovery passes over the outgoing key's link, and its checkpoint entry, where the vault's record at
/// the seq names a later key at the same root. Where the record names another root, the replay refuses the line.
#[test]
fn a_third_keys_recovery_passes_over_a_copy_the_vault_replaced() {
    let mut node = capped(Node::new("replaced-copies"));
    let entry = node.anchor.clone();
    withhold(&mut node, 2 * CAP + 2, CAP);
    let link = rebuilt(&mut node).pop().unwrap().checkpoint;
    node.seq.sequence(Command::Tick).unwrap().unwrap();
    node.seq.flush().unwrap();
    let Node { seq, dir, .. } = node;
    let domain = CheckpointDomain { chain_id: seq.chain_id, vault: seq.vault };
    drop(seq);
    // The outgoing key signed the log; a promoted key, in a later epoch, signed both again; a third key recovers.
    let outgoing = AccountId(EnclaveKey::test_key().address());
    let (promoted, third) = (AccountId([0x51; 20]), AccountId([0x52; 20]));
    // The vault's records: the outgoing key's for every checkpoint of the log up to the link, but where the promoted
    // key's record at a seq replaces it.
    let held: Vec<Checkpoint> = log_entries(&dir)
        .into_iter()
        .filter_map(|entry| match entry {
            LogEntry::Checkpoint(checkpoint) => Some(checkpoint),
            LogEntry::Link(link) => Some(link.work.checkpoint),
            _ => None,
        })
        .filter(|checkpoint| checkpoint.seq <= link.seq)
        .collect();
    let replay = |records: &[(&Checkpoint, &str)]| {
        let parent = CheckpointParent { has_checkpoint: true, seq: link.seq, root: link.root.parse().unwrap() };
        let record = |checkpoint: &Checkpoint| {
            let replaced = records.iter().find(|(at, _)| at.seq == checkpoint.seq);
            let (signer, signer_epoch) = if replaced.is_some() { (promoted, 2) } else { (outgoing, 1) };
            let root = replaced.map_or_else(|| checkpoint.root.clone(), |(_, root)| (*root).to_owned());
            AcceptedCheckpoint { seq: checkpoint.seq, root, signer, signer_epoch }
        };
        let history = SignerHistory {
            checkpoints: held.iter().map(record).collect(),
            epochs: BTreeMap::from([(1, outgoing), (2, promoted), (3, third)]),
            ..SignerHistory::default()
        };
        let workers = ReplayWorkers::available();
        Sequencer::read_log_with_authorities(
            &dir,
            Some(domain),
            Some(third),
            Some(parent),
            history,
            |_| {},
            None,
            None,
            None,
            workers,
        )
    };
    replay(&[(&entry, &entry.root), (&link, &link.root)]).expect("the outgoing key's copies are passed over");
    let other = format!("0x{}", hex::encode([7; 32]));
    let refused = replay(&[(&entry, &entry.root), (&link, &other)]).err().expect("a link at another root");
    assert!(format!("{refused:#}").contains("accepted historical authority"), "{refused:#}");
    let refused = replay(&[(&entry, &other), (&link, &link.root)]).err().expect("an entry at another root");
    assert!(format!("{refused:#}").contains("accepted historical authority"), "{refused:#}");
}
