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
/// prefixes reach. A replay takes the link's prefix from the link the log holds, so the log still replays whole.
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

/// A takeover's cut to a checkpoint the vault holds as a rebuilt link keeps the log through the link's command and
/// drops the links, which the log holds after later commands. A repeat, as after a crash, finds the same end, and a
/// start on the cut log goes on from the link as the vault's checkpoint the log lacks.
#[test]
fn a_cut_to_a_link_keeps_its_command_and_a_start_goes_on_from_it() {
    let mut node = capped(Node::new("interval-links-cut"));
    withhold(&mut node, 2 * CAP + 2, CAP);
    let links = rebuilt(&mut node);
    node.seq.sequence(Command::Tick).unwrap().unwrap();
    node.seq.checkpoint().unwrap();
    node.seq.flush().unwrap();
    let last = links.last().unwrap().checkpoint.clone();
    let Node { seq, dir, clock, .. } = node;
    drop(seq);

    let to =
        crate::checkpoints::Takeover { seq: last.seq, root: last.root.clone(), signer: last.signer.parse().unwrap() };
    crate::standby::cut_marked(&dir, &to).unwrap();
    let ends = |dir: &std::path::Path| {
        let entries = log_entries(dir);
        let commands = entries.iter().filter_map(|entry| match entry {
            LogEntry::Command(command) => Some(command.sequenced.seq),
            _ => None,
        });
        (commands.max(), entries.iter().any(|entry| matches!(entry, LogEntry::Link(_))))
    };
    assert_eq!(
        ends(&dir),
        (Some(last.seq), false),
        "the log ends at the link's command, the links logged after it gone"
    );
    crate::standby::cut_to_seal(&dir, last.seq).unwrap();
    assert_eq!(ends(&dir), (Some(last.seq), false), "a repeat finds the same end");

    let parent = CheckpointParent { has_checkpoint: true, seq: last.seq, root: last.root.parse().unwrap() };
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
    let (withdrawals, _signed) = mpsc::unbounded_channel();
    let mut seq = Sequencer::recover_from(log, cfg, key, broadcast::channel(16).0, withdrawals).unwrap();
    seq.trust(sample_around(clock.as_ref())).unwrap();
    assert_eq!(seq.gate.as_ref().unwrap().parent, parent, "the chain goes on from the link");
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
    let seq = &node.seq;
    let anchor =
        CheckpointParent { has_checkpoint: true, seq: node.anchor.seq, root: node.anchor.root.parse().unwrap() };
    let prefix = B256::from(seq.command_prefix);
    let rebuild = |anchor, prefix| Rebuild {
        log: node.dir.clone(),
        snapshots: None,
        domain: crate::log::CheckpointDomain { chain_id: seq.chain_id, vault: seq.vault },
        key: seq.key.clone(),
        plan: LinkPlan {
            anchor,
            max: CAP,
            through: seq.last_seq().unwrap(),
            epoch: seq.signer_epoch,
            assignment: crate::log::Assignment::default(),
        },
        inputs: seq.inputs.clone(),
        signers: BTreeMap::new(),
        prefix,
    };
    assert_eq!(rebuild(anchor, prefix).run().unwrap().len(), 1, "the log as the sequencer wrote it");
    let elsewhere = CheckpointParent { root: B256::repeat_byte(5), ..anchor };
    let e = rebuild(elsewhere, prefix).run().err().expect("another anchor root");
    assert!(format!("{e:#}").contains("not the anchor's"), "{e:#}");
    let e = rebuild(anchor, B256::repeat_byte(6)).run().err().expect("another prefix");
    assert!(format!("{e:#}").contains("not the sequencer's"), "{e:#}");
}

// ── Helpers ──

/// Withholds every checkpoint for `commands` ticks, as a retired signer does, then lets them be signed again, and
/// returns the root, prefix and seal link the sequencer held at each boundary `cap` apart after the anchor.
fn withhold(node: &mut Node, commands: u64, cap: u64) -> BTreeMap<u64, (B256, B256, B256)> {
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
fn rebuilt(node: &mut Node) -> Vec<Work> {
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
