//! The interval links a checkpoint chain lacks, rebuilt from the log: a boundary whose checkpoint was withheld leaves
//! every later checkpoint past the store's cap, until the links are rebuilt and logged.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use alloy::primitives::B256;
use engine_core::types::AccountId;

use super::hold_back::{Node, config};
use super::interval::{CAP, capped};
use super::*;
use crate::checkpoints::{Registry, Work};
use crate::log::{CheckpointParent, LogEntry, PrefixRing};
use crate::sequencer::SequencerConfig;
use crate::sequencer::checkpoints::rebuild::Rebuild;
use crate::sequencer::replay::links::LinkPlan;
use crate::test_support::{log_entries, sample_around};

/// A boundary whose checkpoint was withheld leaves every later checkpoint past the store's cap. The next attempt
/// rebuilds the missing links from the log, each over the one before it, at the root, prefix and seal link the
/// sequencer held at its boundary, and logs them. The next checkpoint is signed over the last at once, and the log
/// replays whole.
#[test]
fn a_withheld_boundary_is_rebuilt_from_the_log_and_the_next_checkpoint_follows_the_last_link() {
    let mut node = capped(Node::new("interval-links-rebuild"));
    let anchor = node.anchor.seq;
    let held = withhold(&mut node, 2 * CAP + 2, CAP);

    let links = rebuilt(&mut node);
    let seqs: Vec<u64> = links.iter().map(|work| work.checkpoint.seq).collect();
    assert_eq!(seqs, [anchor + CAP, anchor + 2 * CAP], "a link at each boundary past the anchor");
    let mut parent = CheckpointParent { has_checkpoint: true, seq: anchor, root: node.anchor.root.parse().unwrap() };
    for link in &links {
        let checkpoint = &link.checkpoint;
        let (root, prefix, seal_link) = held[&checkpoint.seq];
        assert_eq!(checkpoint.parent, Some(parent), "each link extends the last");
        assert_eq!(checkpoint.root, format!("{root:#x}"), "the root the sequencer held there");
        let v3 = checkpoint.v3.as_ref().unwrap();
        assert_eq!((v3.prefix, v3.seal_link), (prefix, seal_link), "the prefix and seal link it held there");
        parent = CheckpointParent { has_checkpoint: true, seq: checkpoint.seq, root };
    }
    assert_eq!(logged_links(&node), seqs, "the links are logged where the gate took them");

    // The next checkpoint is due at once over the last link, final or not.
    node.seq.sequence(Command::Tick).unwrap().unwrap();
    node.seq.checkpoint().unwrap();
    let next = node.queued.try_recv().expect("a checkpoint over the last link").checkpoint;
    assert_eq!(next.parent, Some(parent));
    node.seq.flush().unwrap();
    Sequencer::read_log(&node.dir, |_| {}).expect("the log replays whole");
}

/// The checkpoint after a rebuild names a link up to the cap before it, further back than a replay's recent
/// prefixes reach. A replay takes the link's prefix from the link the log holds, so the log still replays whole. A
/// later link at that seq with another prefix, though the node's key signed it, conflicts with the prefix the replay
/// kept there, and the replay refuses it.
#[test]
fn a_replay_reads_the_checkpoint_over_a_link_further_back_than_its_recent_prefixes() {
    let cap = PrefixRing::CAPACITY as u64 + 500;
    let mut node = Node::new("interval-links-far");
    let anchor = node.anchor.seq;
    node.seq.checkpoint_every = u64::MAX;
    node.seq.gate.as_mut().unwrap().max_interval = Some(cap);
    let past = PrefixRing::CAPACITY as u64 + 100;
    withhold(&mut node, cap + past, cap);
    let links = rebuilt(&mut node);
    assert_eq!(links.iter().map(|work| work.checkpoint.seq).collect::<Vec<_>>(), [anchor + cap]);

    node.seq.sequence(Command::Tick).unwrap().unwrap();
    node.seq.checkpoint().unwrap();
    let next = node.queued.try_recv().expect("a checkpoint over the link").checkpoint;
    assert!(next.seq - (anchor + cap) > PrefixRing::CAPACITY as u64, "the link is past the recent prefixes");
    node.seq.flush().unwrap();
    Sequencer::read_log(&node.dir, |_| {}).expect("the log replays whole");

    let key = node.seq.key.clone();
    let mut work = links[0].clone();
    let (seq, parent) = (work.checkpoint.seq, work.checkpoint.parent.unwrap());
    let v3 = crate::log::CheckpointV3 { prefix: B256::repeat_byte(9), ..work.checkpoint.v3.unwrap() };
    let root: B256 = work.checkpoint.root.parse().unwrap();
    let domain = crate::log::CheckpointDomain { chain_id: node.seq.chain_id, vault: node.seq.vault };
    let (signature, pq_signature) = key.sign_checkpoint_v3(domain, seq, &root.0, parent, &v3).unwrap().fields();
    work.checkpoint = crate::log::Checkpoint { signature, pq_signature, v3: Some(v3), ..work.checkpoint };
    node.seq.record(LogEntry::Link(crate::log::LinkEntry::sign(work, &key).unwrap())).unwrap();
    node.seq.flush().unwrap();
    let e = Sequencer::read_log(&node.dir, |_| {}).err().expect("a link at the seq with another prefix");
    assert!(format!("{e:#}").contains("the replay kept"), "{e:#}");
}

/// A restart before the links are final takes them back from the log as outstanding checkpoints over the vault's
/// final one, with the checkpoint signed over the last, and a reservation of a link passes the start's check.
#[test]
fn a_restart_takes_the_logged_links_back_as_outstanding_checkpoints() {
    let mut node = capped(Node::new("interval-links-restart"));
    let anchor = node.anchor.seq;
    withhold(&mut node, 2 * CAP + 2, CAP);
    let links = rebuilt(&mut node);
    node.seq.sequence(Command::Tick).unwrap().unwrap();
    node.seq.checkpoint().unwrap();
    let next = node.queued.try_recv().expect("a checkpoint over the last link").checkpoint;
    node.seq.flush().unwrap();
    let Node { seq, dir, clock, anchor: final_checkpoint, .. } = node;
    drop(seq);

    let parent = CheckpointParent { has_checkpoint: true, seq: anchor, root: final_checkpoint.root.parse().unwrap() };
    let (sink, _queued) = mpsc::channel(64);
    let cfg = SequencerConfig {
        checkpoint_parent: parent,
        checkpoint_max_interval: Some(CAP),
        checkpoint_every: u64::MAX,
        ..config(&dir, &clock, sink, Registry::default(), None)
    };
    let key = Arc::new(EnclaveKey::test_key());
    let domain = crate::log::CheckpointDomain { chain_id: cfg.chain_id, vault: cfg.vault };
    let signer = Some(AccountId(key.address()));
    let log = Sequencer::read_log_for_recovery(&dir, Some(domain), signer, Some(parent), |_| {}).unwrap();
    log.validate_submission(parent, Some(&links[0].checkpoint)).expect("a reserved link is the log's");
    let (withdrawals, _signed) = mpsc::unbounded_channel();
    let mut seq = Sequencer::recover_from(log, cfg, key, broadcast::channel(16).0, withdrawals).unwrap();
    let recovered: Vec<u64> = seq.take_recovery_checkpoints().iter().map(|work| work.checkpoint.seq).collect();
    let expected: Vec<u64> = links.iter().map(|work| work.checkpoint.seq).chain([next.seq]).collect();
    assert_eq!(recovered[1..], expected, "the anchor, then the links and the checkpoint over the last");
    seq.trust(sample_around(clock.as_ref())).unwrap();
    assert_eq!(seq.gate.as_ref().unwrap().parent.seq, next.seq, "the chain goes on from the checkpoint over them");
}

/// A restart while the vault's finalized checkpoint is the last rebuilt link anchors its recovery on that link. The
/// anchor is the link's signed checkpoint and its work, as the checkpoint worker checks its signature. It is so where
/// the log holds the link after later commands, and where the link follows its own command last, as a rebuild that
/// finished before the next command logs it. The anchor's stamp is the link's command's.
#[test]
fn a_restart_while_the_vault_holds_a_link_anchors_on_its_signed_checkpoint() {
    let mut node = capped(Node::new("interval-links-anchor"));
    withhold(&mut node, 2 * CAP + 2, CAP);
    let work = rebuilt(&mut node).pop().unwrap();
    let link = work.checkpoint.clone();
    node.seq.sequence(Command::Tick).unwrap().unwrap();
    node.seq.flush().unwrap();
    let Node { seq, dir, .. } = node;
    let domain = crate::log::CheckpointDomain { chain_id: seq.chain_id, vault: seq.vault };
    drop(seq);
    let parent = CheckpointParent { has_checkpoint: true, seq: link.seq, root: link.root.parse().unwrap() };
    let signer = Some(AccountId(EnclaveKey::test_key().address()));
    let stamp = log_entries(&dir).into_iter().find_map(|entry| match entry {
        LogEntry::Command(command) if command.sequenced.seq == link.seq => Some(command.sequenced.ts),
        _ => None,
    });
    let anchored = |dir: &std::path::Path| {
        let log = Sequencer::read_log_for_recovery(dir, Some(domain), signer, Some(parent), |_| {}).unwrap();
        let anchor = log.replayed.recovery_anchor_work.as_ref().expect("the recovery's anchor");
        assert_eq!(serde_json::to_value(anchor).unwrap(), serde_json::to_value(&work).unwrap(), "the link's work");
        crate::checkpoints::signature::verify_domain(&anchor.checkpoint, domain)
            .expect("a signature the worker checks");
        assert_eq!(log.replayed.anchor_ts, stamp, "the stamp of the link's command");
        log.replayed.engine.last_seq()
    };
    assert!(anchored(&dir) > Some(link.seq), "commands follow the link's");
    // The same log ending at the link's command, with the link right after it.
    let last = crate::test_support::scratch_dir("interval-links-anchor-last");
    crate::test_support::copy_dir(&dir, &last);
    let segments = crate::log::list_segments(&last).unwrap();
    let [(_, segment)] = &segments[..] else { panic!("one segment") };
    let text = std::fs::read_to_string(segment).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let parsed = |line: &str| serde_json::from_str::<LogEntry>(line).unwrap();
    let command =
        lines.iter().position(|line| matches!(parsed(line), LogEntry::Command(c) if c.sequenced.seq == link.seq));
    let entry = lines.iter().find(|line| matches!(parsed(line), LogEntry::Link(l) if l.work.checkpoint == link));
    let kept: Vec<&str> = lines[..=command.unwrap()].iter().copied().chain(entry.copied()).collect();
    std::fs::write(segment, kept.join("\n") + "\n").unwrap();
    assert_eq!(anchored(&last), Some(link.seq), "the log ends at the link");
}

/// A takeover's cut to a checkpoint that the copy holds as a rebuilt link ends the copy at the link's command, with the
/// links after it in order and the last one last. A checkpoint entry at the same seq and root that the vault refused,
/// logged after later commands, goes with them. The rollback that the cut keeps beside the copy stands against what the
/// cut leaves.
#[test]
fn a_cut_to_a_link_ends_the_copy_at_its_command_and_the_links() {
    let mut node = capped(Node::new("interval-links-cut"));
    withhold(&mut node, 2 * CAP + 2, CAP);
    let links = rebuilt(&mut node);
    node.seq.sequence(Command::Tick).unwrap().unwrap();
    node.seq.checkpoint().unwrap();
    node.seq.sequence(Command::Tick).unwrap().unwrap();
    let last = links.last().unwrap().checkpoint.clone();
    // A checkpoint entry at the link's seq and root, as an outgoing key's the vault refused, hides nothing.
    node.seq.record(LogEntry::Checkpoint(last.clone())).unwrap();
    node.seq.flush().unwrap();
    let Node { seq, dir, .. } = node;
    drop(seq);

    let to =
        crate::checkpoints::Takeover { seq: last.seq, root: last.root.clone(), signer: last.signer.parse().unwrap() };
    crate::standby::keep_rollback(&dir, &to).unwrap();
    crate::standby::cut_marked(&dir, &to).unwrap();
    let entries = log_entries(&dir);
    let kept: Vec<&crate::log::Checkpoint> = entries
        .iter()
        .rev()
        .map_while(|entry| match entry {
            LogEntry::Link(link) => Some(&link.work.checkpoint),
            _ => None,
        })
        .collect();
    let expected: Vec<&crate::log::Checkpoint> = links.iter().rev().map(|work| &work.checkpoint).collect();
    assert_eq!(kept, expected, "every link, in order, the last one last");
    let command = entries.iter().rev().find_map(|entry| match entry {
        LogEntry::Command(command) => Some(command.sequenced.seq),
        _ => None,
    });
    assert_eq!(command, Some(last.seq), "the links follow the last one's command");
    assert!(!entries.iter().any(|entry| matches!(entry, LogEntry::Checkpoint(held) if held.seq >= last.seq)));
    let rollback = crate::standby::pending_rollback(&dir).unwrap().expect("the cut drops commands");
    assert_eq!(crate::standby::rollback_standing(&dir, &rollback).unwrap(), crate::standby::Standing::Stands);
    assert!(!dir.join("takeover.json").exists());
}

/// The archive's check that the copy holds the vault's finalized checkpoint finds one the copy holds only as a link:
/// with the link's entry in the writer's open segment, as right after the gate logs it, and in a completed one.
#[test]
fn the_archives_finality_check_finds_a_link_in_an_open_or_completed_segment() {
    let mut node = capped(Node::new("interval-links-archive"));
    withhold(&mut node, 2 * CAP + 2, CAP);
    let link = rebuilt(&mut node)[0].checkpoint.clone();
    node.seq.flush().unwrap();
    let root_in = |label: &str, node: &Node| {
        // The node's log, a segment every four commands: the link's seq is in a completed segment, and its entry,
        // logged after later commands, wherever the log has gone on to.
        let copy = crate::test_support::scratch_dir(label);
        std::fs::create_dir_all(&copy).unwrap();
        let log = crate::log::SegmentedLog::open(&copy, |_| Ok(())).unwrap();
        let mut writer = log.into_writer(4, tokio::sync::watch::channel(Default::default()).0).unwrap();
        for entry in log_entries(&node.dir) {
            writer.append(&entry).unwrap();
        }
        writer.flush().unwrap();
        drop(writer);
        let view = crate::test_support::published_manifest(&copy).borrow().clone();
        assert!(link.seq < view.unlisted_from().unwrap(), "the link's seq is in a completed segment");
        crate::archive::checkpoint_root(&copy, &view, link.seq).unwrap()
    };
    assert_eq!(root_in("interval-links-archive-open", &node), Some(link.root.clone()), "in the open segment");
    for _ in 0..8 {
        node.seq.sequence(Command::Tick).unwrap().unwrap();
    }
    node.seq.flush().unwrap();
    assert_eq!(root_in("interval-links-archive-done", &node), Some(link.root.clone()), "in a completed segment");
}

/// Links a rebuild gives once the gate's parent has moved, as a supersession moves it while the rebuild runs, extend no
/// chain the store takes: the gate drops them, logs and posts none, and plans again from where it stands.
#[test]
fn links_over_a_parent_the_gate_has_left_are_dropped() {
    let mut node = capped(Node::new("interval-links-moved"));
    withhold(&mut node, 2 * CAP + 2, CAP);
    node.seq.checkpoint().unwrap();
    assert!(node.seq.gate.as_ref().unwrap().links.rebuilding(), "the first attempt starts a rebuild");
    let moved = CheckpointParent { has_checkpoint: true, seq: node.anchor.seq + 1, root: B256::repeat_byte(7) };
    node.seq.gate.as_mut().unwrap().parent = moved;
    let started = Instant::now();
    while node.seq.gate.as_ref().unwrap().links.rebuilding() {
        node.seq.checkpoint().unwrap();
        assert!(started.elapsed() < Duration::from_secs(60), "the rebuild answers within a minute");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(logged_links(&node).is_empty(), "no link over the parent the gate left is logged");
    assert!(node.queued.try_recv().is_err(), "nor posted");
}

/// A rebuild signs no link over a log that does not replay to the anchor's root, nor over one that does not reach the
/// sequencer's command prefix at its last command, which chains every command the host's log gave it.
#[test]
fn a_rebuild_refuses_a_log_that_misses_the_anchors_root_or_the_sequencers_prefix() {
    let mut node = capped(Node::new("interval-links-refused"));
    withhold(&mut node, CAP + 2, CAP);
    let anchor =
        CheckpointParent { has_checkpoint: true, seq: node.anchor.seq, root: node.anchor.root.parse().unwrap() };
    let (through, prefix) = (node.seq.last_seq().unwrap(), B256::from(node.seq.command_prefix));
    let rebuild = |anchor, prefix| rebuild_over(&node, anchor, (through, prefix));
    assert_eq!(rebuild(anchor, prefix).run().unwrap().len(), 1, "the log as the sequencer wrote it");
    let elsewhere = CheckpointParent { root: B256::repeat_byte(5), ..anchor };
    let e = rebuild(elsewhere, prefix).run().err().expect("another anchor root");
    assert!(format!("{e:#}").contains("not the anchor's"), "{e:#}");
    let e = rebuild(anchor, B256::repeat_byte(6)).run().err().expect("another prefix");
    assert!(format!("{e:#}").contains("not the sequencer's"), "{e:#}");
}

/// A rebuild reads on past the command it was planned through to the log's end, taking a link at every boundary it
/// passes, and names the last command it read with the prefix after it, which the gate holds to its own.
#[test]
fn a_rebuild_reads_on_to_the_logs_end() {
    let mut node = capped(Node::new("interval-links-read-on"));
    let held = withhold(&mut node, 4 * CAP + 2, CAP);
    let a = node.anchor.seq;
    let anchor = CheckpointParent { has_checkpoint: true, seq: a, root: node.anchor.root.parse().unwrap() };
    let links = rebuild_over(&node, anchor, (a + CAP, held[&(a + CAP)].1)).run().unwrap();
    let seqs: Vec<u64> = links.iter().map(|rebuilt| rebuilt.link.work.checkpoint.seq).collect();
    assert_eq!(seqs, [a + CAP, a + 2 * CAP, a + 3 * CAP, a + 4 * CAP], "a link at every boundary to the log's end");
    let end = (node.seq.last_seq().unwrap(), B256::from(node.seq.command_prefix));
    assert_eq!(links[0].end, Some(end), "the last command read, with the sequencer's prefix there");
}

/// A rebuild's replay applies only the links of its signers, the keys whose checkpoints the log holds. Another key's
/// link at a boundary, signing a prefix the log never held, is passed over: the rebuild takes the links the gate logged
/// there before, while it applies the node's own links.
#[test]
fn a_rebuild_passes_over_a_link_another_key_signed() {
    let mut node = capped(Node::new("interval-links-foreign"));
    withhold(&mut node, 2 * CAP + 2, CAP);
    let logged = rebuilt(&mut node);
    // Another key's link at the first boundary, over the same parent, signing a prefix the log never held.
    let other = crate::tee::EnclaveKey::generate();
    let mut work = logged[0].clone();
    let (seq, parent) = (work.checkpoint.seq, work.checkpoint.parent.unwrap());
    let v3 = crate::log::CheckpointV3 { prefix: B256::repeat_byte(9), ..work.checkpoint.v3.unwrap() };
    let root: B256 = work.checkpoint.root.parse().unwrap();
    let domain = crate::log::CheckpointDomain { chain_id: node.seq.chain_id, vault: node.seq.vault };
    let (signature, pq_signature) = other.sign_checkpoint_v3(domain, seq, &root.0, parent, &v3).unwrap().fields();
    work.checkpoint = crate::log::Checkpoint {
        signature,
        pq_signature,
        signer: other.address_hex(),
        v3: Some(v3),
        ..work.checkpoint
    };
    node.seq.record(LogEntry::Link(crate::log::LinkEntry::sign(work, &other).unwrap())).unwrap();
    node.seq.flush().unwrap();

    let anchor =
        CheckpointParent { has_checkpoint: true, seq: node.anchor.seq, root: node.anchor.root.parse().unwrap() };
    let (through, prefix) = (node.seq.last_seq().unwrap(), B256::from(node.seq.command_prefix));
    let mut rebuild = rebuild_over(&node, anchor, (through, prefix));
    let own = node.seq.key.pair();
    rebuild.signers = BTreeMap::from([(own.address, own)]);
    let links = rebuild.run().expect("the other key's link is passed over");
    let taken: Vec<_> = links.iter().map(|rebuilt| &rebuilt.link.work.checkpoint).collect();
    assert_eq!(taken.len(), logged.len(), "a link at each boundary");
    for (taken, logged) in taken.into_iter().zip(&logged) {
        let logged = &logged.checkpoint;
        assert_eq!((taken.seq, &taken.root, taken.parent), (logged.seq, &logged.root, logged.parent));
        assert_eq!(taken.v3.unwrap().prefix, logged.v3.unwrap().prefix, "the prefix the log held");
    }
}

/// A link the worker superseded for its past signer epoch and the gate rebuilt at the same seq and root in a later
/// epoch is not dead, nor is the link signed over it. One signed again in the dead link's own epoch is, and so is a
/// later epoch's checkpoint over a dead one that was never signed again, or over one that died again since. A link at
/// a dead checkpoint's seq and root over another parent is not dead either.
#[test]
fn a_link_rebuilt_in_a_later_epoch_is_not_dead() {
    let link = |seq: u64, parent: Option<u64>, epoch: u64| {
        let root = |seq: u64| B256::from([seq as u8; 32]);
        let parent = parent.map(|seq| CheckpointParent { has_checkpoint: true, seq, root: root(seq) });
        let v3 = crate::log::CheckpointV3 {
            prefix: B256::ZERO,
            stamp: 0,
            inputs: B256::ZERO,
            epoch,
            assignment: Default::default(),
            seal_link: B256::ZERO,
            points: B256::ZERO,
        };
        let checkpoint = crate::log::Checkpoint {
            parent,
            seq,
            root: format!("{:#x}", root(seq)),
            signature: String::new(),
            pq_signature: None,
            signer: String::new(),
            domain: None,
            deferred_withdrawals: true,
            v3: Some(v3),
        };
        Work::capture(checkpoint, Default::default(), &engine_core::Engine::new())
    };
    let mut dead = crate::checkpoints::Dead::default();
    dead.kill(&link(20, Some(10), 1).checkpoint);
    assert!(dead.takes(&link(30, Some(20), 1)), "the link over the dead one, in its epoch");
    assert!(!dead.takes(&link(20, Some(10), 2)), "the link rebuilt in a later epoch");
    assert!(!dead.takes(&link(30, Some(20), 2)), "the link over it, in that epoch");
    assert!(dead.takes(&link(20, Some(10), 1)), "the dead link itself");
    dead.kill(&link(50, Some(40), 1).checkpoint);
    assert!(dead.takes(&link(60, Some(50), 2)), "a later epoch's checkpoint over one never signed again");
    // The link signed again in epoch 2 dies again in epoch 3: what was signed over it in epoch 2 dies with it.
    dead.kill(&link(20, Some(10), 2).checkpoint);
    assert!(dead.takes(&link(30, Some(20), 2)), "the epoch 2 link over it, signed again before it died again");
    assert!(!dead.takes(&link(20, Some(10), 3)), "the link signed again in epoch 3");
    // A link rebuilt over a fallback chain at the seq and root of a dead main checkpoint, in the same epoch, is live,
    // and so is the link rebuilt over it, though the main checkpoint's own link there died with it.
    dead.kill(&link(202, Some(148), 1).checkpoint);
    assert!(dead.takes(&link(266, Some(202), 1)), "the main link over the dead checkpoint");
    assert!(!dead.takes(&link(202, Some(138), 1)), "the link over another parent");
    assert!(!dead.takes(&link(266, Some(202), 1)), "the link rebuilt over it");
    assert!(dead.takes(&link(202, Some(148), 1)), "the dead main checkpoint itself");
    // A branch a final checkpoint does not reach dies with its first checkpoint. The rest of the branch dies only for
    // its parent. So the links rebuilt over the final checkpoint at the branch's seqs and roots live.
    let mut dead = crate::checkpoints::Dead::default();
    let branch = [link(338, Some(300), 1), link(402, Some(338), 1)];
    dead.off_chain(&link(274, Some(210), 1).checkpoint, &branch);
    assert!(branch.iter().all(|work| dead.holds(work)), "the whole branch");
    assert!(!dead.takes(&link(338, Some(274), 1)), "the link rebuilt over the final checkpoint");
    assert!(!dead.holds(&branch[1]), "the rest of the branch, over a revived parent");
    assert!(!dead.takes(&link(402, Some(338), 1)), "the link rebuilt over it");
    assert!(dead.holds(&branch[0]), "the branch's first, dead for itself");
    // The rebuilt links reach the worker's pass over the final chain before either has been taken. A branch's later
    // member, passed over after its first one was dropped, is dead only for its parent.
    let mut dead = crate::checkpoints::Dead::default();
    dead.off_chain(&link(274, Some(210), 1).checkpoint, &branch[..1]);
    dead.off_chain(&link(274, Some(210), 1).checkpoint, &branch[1..]);
    let rebuilt = [link(338, Some(274), 1), link(402, Some(338), 1)];
    dead.off_chain(&link(274, Some(210), 1).checkpoint, &rebuilt);
    assert!(rebuilt.iter().all(|work| !dead.takes(work)), "the links the final chain reaches");
    // A checkpoint off the final chain over a parent revived there is dead for itself, so it stays dead.
    let mut dead = crate::checkpoints::Dead::default();
    dead.kill(&link(202, Some(148), 1).checkpoint);
    assert!(!dead.takes(&link(202, Some(138), 1)), "the link revived at the dead checkpoint's seq and root");
    let (marker, fallback) = (link(250, Some(202), 1), link(266, Some(202), 1));
    dead.off_chain(&marker.checkpoint, std::slice::from_ref(&fallback));
    assert!(dead.takes(&fallback), "the fallback link beside the final marker");
}

// ── Helpers ──

/// A rebuild of `node`'s log over `anchor`, planned through the command at `through` with the prefix after it.
fn rebuild_over(node: &Node, anchor: CheckpointParent, (through, prefix): (u64, B256)) -> Rebuild {
    let seq = &node.seq;
    Rebuild {
        log: node.dir.clone(),
        snapshots: None,
        domain: crate::log::CheckpointDomain { chain_id: seq.chain_id, vault: seq.vault },
        key: seq.key.clone(),
        plan: LinkPlan { anchor, max: CAP, through, epoch: seq.signer_epoch, assignment: Default::default() },
        inputs: seq.inputs.clone(),
        signers: BTreeMap::new(),
        prefix,
    }
}

/// Withholds every checkpoint for `commands` ticks, as a retired signer does, then lets them be signed again, and
/// returns the root, prefix and seal link the sequencer held at each boundary `cap` apart after the anchor.
pub(super) fn withhold(node: &mut Node, commands: u64, cap: u64) -> BTreeMap<u64, (B256, B256, B256)> {
    let anchor = node.anchor.seq;
    node.seq.gate.as_mut().unwrap().retired = true;
    let mut held = BTreeMap::new();
    for _ in 0..commands {
        node.seq.sequence(Command::Tick).unwrap().unwrap();
        let seq = node.seq.last_seq().unwrap();
        if (seq - anchor).is_multiple_of(cap) {
            let root = node.seq.checkpoint_root(seq).unwrap();
            held.insert(seq, (root, B256::from(node.seq.command_prefix), node.seq.command_link));
        }
    }
    assert!(node.queued.try_recv().is_err(), "nothing signed while withheld");
    node.seq.gate.as_mut().unwrap().retired = false;
    node.seq.flush().unwrap();
    held
}

/// Attempts checkpoints until the rebuild has given its links to the worker, and returns them.
pub(super) fn rebuilt(node: &mut Node) -> Vec<Work> {
    let started = Instant::now();
    loop {
        node.seq.checkpoint().unwrap();
        let links: Vec<Work> = std::iter::from_fn(|| node.queued.try_recv().ok()).collect();
        if !links.is_empty() {
            return links;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "the links are rebuilt within a minute");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The seqs of the links the node's log holds, in log order.
fn logged_links(node: &Node) -> Vec<u64> {
    let links = log_entries(&node.dir).into_iter().filter_map(|entry| match entry {
        LogEntry::Link(link) => Some(link.work.checkpoint.seq),
        _ => None,
    });
    links.collect()
}
