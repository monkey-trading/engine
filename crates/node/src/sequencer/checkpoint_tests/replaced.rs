//! Tests that a third key's recovery passes over a superseded key's copy of a checkpoint that the vault took from
//! another key at the same seq and root. Such a copy stays in a promoted key's log when the promoted key rebuilt a link
//! that the outgoing key logged and never posted. A line at the seq with another root than the vault's record still
//! refuses the replay.

use std::collections::BTreeMap;
use std::path::Path;

use alloy::primitives::B256;
use engine_core::types::AccountId;

use super::hold_back::Node;
use super::interval::{CAP, capped};
use super::rebuild::{rebuilt, withhold};
use super::*;
use crate::checkpoints::{AcceptedCheckpoint, SignerHistory, Work};
use crate::log::{Checkpoint, CheckpointDomain, CheckpointParent, LinkEntry, LogEntry, ReplayWorkers};
use crate::sequencer::ReplayedLog;
use crate::test_support::{copy_dir, log_entries, scratch_dir};

/// The log's key, `EnclaveKey::test_key`, is the promoted key. The outgoing key signed its own copies of the last link
/// and of the checkpoint over it, which the vault never took. A third key's recovery passes over both copies and
/// anchors on the promoted key's checkpoint. It also does so where the vault's checkpoint is the link at the log's end.
/// There the log holds the outgoing key's checkpoint entry at the link's seq and root too, and a start anchors on the
/// promoted key's link. Where the vault's record names another root, the outgoing key's copy refuses the replay.
#[test]
fn a_third_keys_recovery_passes_over_a_copy_the_vault_replaced() {
    let mut node = capped(Node::new("replaced-copies"));
    withhold(&mut node, 2 * CAP + 2, CAP);
    let link = rebuilt(&mut node).pop().unwrap();
    // The next command's batch logs the links and the checkpoint over them.
    node.seq.sequence(Command::Tick).unwrap().unwrap();
    node.seq.flush().unwrap();
    let Node { seq, dir, .. } = node;
    let domain = CheckpointDomain { chain_id: seq.chain_id, vault: seq.vault };
    drop(seq);
    let over = log_entries(&dir)
        .into_iter()
        .rev()
        .find_map(|entry| match entry {
            LogEntry::Checkpoint(checkpoint) => Some(checkpoint),
            _ => None,
        })
        .unwrap();
    assert!(over.seq > link.checkpoint.seq, "the log holds the checkpoint over the link");
    let outgoing_key = EnclaveKey::generate();
    let outgoing = AccountId(outgoing_key.address());
    let promoted = AccountId(EnclaveKey::test_key().address());
    let third = AccountId([0x52; 20]);

    // The outgoing key logged its copies first, so each goes right before the promoted key's line.
    let copy = Work { checkpoint: signed(&link.checkpoint, &outgoing_key, domain), ..link.clone() };
    let copy = LinkEntry::sign(copy, &outgoing_key).unwrap();
    let (lines, write) = segment(&dir);
    let mut rewritten = Vec::new();
    for line in lines {
        match parsed(&line) {
            LogEntry::Link(entry) if entry.work.checkpoint == link.checkpoint => {
                rewritten.push(serde_json::to_string(&LogEntry::Link(copy.clone())).unwrap());
            }
            LogEntry::Checkpoint(checkpoint) if checkpoint == over => {
                let copy = signed(&over, &outgoing_key, domain);
                rewritten.push(serde_json::to_string(&LogEntry::Checkpoint(copy)).unwrap());
            }
            _ => {}
        }
        rewritten.push(line);
    }
    write(&rewritten);

    // Replays the log under the third key, with the vault's record of each checkpoint that the promoted key logged up
    // to `anchor`. Each record holds the checkpoint's root, or the root that `moved` names at its seq. The vault took
    // none of the outgoing key's checkpoints.
    let replay = |dir: &Path, anchor: &Checkpoint, moved: Option<(u64, &str)>| {
        let checkpoints = log_entries(dir)
            .into_iter()
            .filter_map(|entry| match entry {
                LogEntry::Checkpoint(checkpoint) => Some(checkpoint),
                LogEntry::Link(link) => Some(link.work.checkpoint),
                _ => None,
            })
            .filter(|checkpoint| {
                checkpoint.seq <= anchor.seq
                    && checkpoint.signer.parse::<AccountId>().is_ok_and(|signer| signer == promoted)
            })
            .map(|checkpoint| {
                let root =
                    moved.filter(|(seq, _)| *seq == checkpoint.seq).map_or(checkpoint.root, |(_, root)| root.into());
                AcceptedCheckpoint { seq: checkpoint.seq, root, signer: promoted, signer_epoch: 2 }
            })
            .collect();
        let history = SignerHistory {
            checkpoints,
            epochs: BTreeMap::from([(1, outgoing), (2, promoted), (3, third)]),
            ..SignerHistory::default()
        };
        let parent = CheckpointParent { has_checkpoint: true, seq: anchor.seq, root: anchor.root.parse().unwrap() };
        Sequencer::read_log_with_authorities(
            dir,
            Some(domain),
            Some(third),
            Some(parent),
            history,
            |_| {},
            None,
            None,
            None,
            ReplayWorkers::available(),
        )
    };
    // The recovery anchors on the promoted key's copy and takes no work of the outgoing key's.
    let anchored = |log: ReplayedLog, at: &Checkpoint| {
        let anchor = log.replayed.recovery_anchor_work.expect("the recovery's anchor");
        assert_eq!(anchor.checkpoint, *at, "the promoted key's copy anchors the recovery");
        crate::checkpoints::signature::verify_domain(&anchor.checkpoint, domain).expect("a signed anchor");
        let signers = log.replayed.recovery_work.iter().map(|work| work.checkpoint.signer.parse::<AccountId>());
        assert!(signers.map(Result::unwrap).all(|signer| signer == promoted), "only the promoted key's work");
    };
    anchored(replay(&dir, &over, None).expect("the outgoing key's copies are passed over"), &over);

    // The same log ending at the link's command and the two copies of the link, as the vault's checkpoint. The outgoing
    // key's checkpoint entry at the link's seq and root follows the command, as its gate logged one there.
    let last = scratch_dir("replaced-copies-link");
    copy_dir(&dir, &last);
    let (lines, write) = segment(&last);
    let command = lines.iter().position(
        |line| matches!(parsed(line), LogEntry::Command(command) if command.sequenced.seq == link.checkpoint.seq),
    );
    let links = lines.iter().filter(
        |line| matches!(parsed(line), LogEntry::Link(entry) if entry.work.checkpoint.seq == link.checkpoint.seq),
    );
    let entry = LogEntry::Checkpoint(signed(&link.checkpoint, &outgoing_key, domain));
    let entry = [serde_json::to_string(&entry).unwrap()];
    let kept: Vec<String> = lines[..=command.unwrap()].iter().chain(&entry).chain(links).cloned().collect();
    write(&kept);
    anchored(
        replay(&last, &link.checkpoint, None).expect("the outgoing key's copies are passed over"),
        &link.checkpoint,
    );
    // A start anchors on the replay's checkpoint there, the promoted key's link, and not on the entry the log holds at
    // the vault's seq (`node::recovery::start_anchor`).
    let log = replay(&last, &link.checkpoint, None).unwrap();
    let observed = log_entries(&last).into_iter().rev().find_map(|entry| match entry {
        LogEntry::Checkpoint(checkpoint) if checkpoint.seq == link.checkpoint.seq => Some(checkpoint),
        _ => None,
    });
    assert!(observed.as_ref().is_some_and(|checkpoint| checkpoint.signer.parse::<AccountId>().ok() == Some(outgoing)));
    let replayed = log.replayed.recovery_anchor_work.as_ref().map(|work| &work.checkpoint);
    let start = crate::node::recovery::start_anchor(Some(link.checkpoint.seq), observed, replayed);
    assert_eq!(start.as_ref(), Some(&link.checkpoint), "the promoted key's link anchors the start");

    let other = format!("0x{}", hex::encode([7; 32]));
    for (at, what) in [(link.checkpoint.seq, "a link"), (over.seq, "a checkpoint entry")] {
        let refused = replay(&dir, &over, Some((at, &other))).err().unwrap_or_else(|| panic!("{what} at another root"));
        assert!(format!("{refused:#}").contains("accepted historical authority"), "{refused:#}");
    }
}

/// Returns `checkpoint` signed with both halves of `key`, as `key`'s copy of it.
pub(super) fn signed(checkpoint: &Checkpoint, key: &EnclaveKey, domain: CheckpointDomain) -> Checkpoint {
    let root: B256 = checkpoint.root.parse().unwrap();
    let (parent, v3) = (checkpoint.parent.unwrap(), checkpoint.v3.as_ref().unwrap());
    let (signature, pq_signature) =
        key.sign_checkpoint_v3(domain, checkpoint.seq, &root.0, parent, v3).unwrap().fields();
    let signer = format!("0x{}", hex::encode(key.address()));
    Checkpoint { signature, pq_signature, signer, ..checkpoint.clone() }
}

/// Returns the lines of the log's one segment, and a function that writes lines in their place.
fn segment(dir: &Path) -> (Vec<String>, impl Fn(&[String])) {
    let segments = crate::log::list_segments(dir).unwrap();
    let [(_, segment)] = &segments[..] else { panic!("one segment") };
    let lines = std::fs::read_to_string(segment).unwrap().lines().map(str::to_owned).collect();
    let segment = segment.clone();
    (lines, move |lines: &[String]| std::fs::write(&segment, lines.join("\n") + "\n").unwrap())
}

/// Returns the entry that `line` holds.
fn parsed(line: &str) -> LogEntry {
    serde_json::from_str(line).unwrap()
}
