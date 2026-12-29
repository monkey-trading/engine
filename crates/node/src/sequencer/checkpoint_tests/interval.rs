//! A checkpoint at least every `max_interval` commands, whatever the poster does: a posting delay leaves a chain of
//! links each exactly one interval after the last, signed although the last is not final and handed to the worker in
//! order when its queue is full, re-queued by a restart from the vault's last accepted link, and followed by a paced
//! checkpoint once they are final.

use std::time::Duration;

use tokio::sync::oneshot;

use super::hold_back::{Node, config};
use super::*;
use crate::checkpoints::Registry;
use crate::log::{Checkpoint, CheckpointParent, LogEntry};
use crate::log_heads::{Head, Publisher};
use crate::sequencer::SequencerConfig;
use crate::sequencer::checkpoints::HandoverGate;
use crate::test_support::sample_around;

/// The store's interval cap, small enough to walk past several times.
pub(super) const CAP: u64 = 5;
/// The slots of the worker's queue in `Node`, every one free once its bootstrap's checkpoints are taken.
const SLOTS: usize = 64;

#[test]
fn a_posting_delay_leaves_a_link_at_every_interval_then_a_paced_checkpoint_once_they_are_final() {
    let mut node = capped(Node::new("interval-chain"));
    let anchor = node.anchor.seq;
    let links = delay(&mut node, 3);
    assert_eq!(seqs(&links), [anchor + CAP, anchor + 2 * CAP, anchor + 3 * CAP]);
    let parents: Vec<u64> = links.iter().map(|link| link.parent.unwrap().seq).collect();
    assert_eq!(parents, [anchor, anchor + CAP, anchor + 2 * CAP], "each link extends the last");
    node.seq.paced_checkpoint().unwrap();
    assert!(node.queued.try_recv().is_err(), "a paced checkpoint waits for the chain to be final");

    // Posting resumes: the worker reports each link final in turn, and the next paced checkpoint is fresh.
    for link in &links {
        node.final_at(link);
    }
    node.seq.checkpoint_every = 1;
    let fresh = node.tick_signs();
    assert_eq!(fresh.parent.unwrap().seq, anchor + 3 * CAP);
    assert_eq!(fresh.seq, anchor + 3 * CAP + 1);
}

#[test]
fn links_the_full_queue_cannot_take_wait_in_the_gate_and_reach_the_worker_in_order() {
    let mut node = capped(Node::new("interval-queue"));
    let anchor = node.anchor.seq;
    let links: Vec<u64> = (1..=SLOTS as u64 + 2).map(|interval| anchor + interval * CAP).collect();
    for _ in 0..links.len() as u64 * CAP {
        node.seq.sequence(Command::Tick).unwrap().unwrap();
    }
    assert_eq!(waiting(&node), links[SLOTS..], "the links past the queue's slots, oldest first");

    // A checkpoint closing no interval is deferred behind them, and each attempt hands the worker the oldest waiting
    // as its queue frees.
    node.seq.sequence(Command::Tick).unwrap().unwrap();
    let mut posted = vec![take(&mut node)];
    node.seq.checkpoint().unwrap();
    assert!(node.seq.gate.as_ref().unwrap().queue_full, "the next checkpoint is deferred behind the links");
    assert_eq!(waiting(&node), links[SLOTS + 1..]);
    posted.extend([take(&mut node), take(&mut node)]);
    node.seq.checkpoint().unwrap();
    posted.extend(std::iter::from_fn(|| node.queued.try_recv().ok()).map(|work| work.checkpoint.seq));
    let next = links[links.len() - 1] + 1;
    assert_eq!(posted, links.into_iter().chain([next]).collect::<Vec<_>>());
}

#[test]
fn a_superseded_link_takes_the_links_waiting_in_the_gate_past_it() {
    let mut node = capped(Node::new("interval-superseded"));
    let anchor = node.anchor.seq;
    for _ in 0..(SLOTS as u64 + 2) * CAP {
        node.seq.sequence(Command::Tick).unwrap().unwrap();
    }
    let first_waiting = node.seq.gate.as_ref().unwrap().unqueued[0].checkpoint.clone();
    node.seq.checkpoint_superseded(&first_waiting, None).unwrap();
    assert_eq!(waiting(&node), Vec::<u64>::new());
    assert_eq!(node.seq.gate.as_ref().unwrap().parent.seq, anchor + SLOTS as u64 * CAP);
}

#[test]
fn a_restart_mid_chain_requeues_the_links_the_vault_has_not_accepted_and_extends_them() {
    let mut node = capped(Node::new("interval-restart"));
    let anchor = node.anchor.seq;
    let links = delay(&mut node, 3);
    node.final_at(&links[0]);
    node.seq.flush().unwrap();
    let Node { seq, dir, clock, .. } = node;
    drop(seq);

    // The vault's last accepted checkpoint is the first link.
    let (sink, mut queued) = mpsc::channel(64);
    let registry = Registry::default();
    let parent = CheckpointParent { has_checkpoint: true, seq: links[0].seq, root: links[0].root.parse().unwrap() };
    let cfg = SequencerConfig {
        checkpoint_parent: parent,
        checkpoint_max_interval: Some(CAP),
        checkpoint_every: u64::MAX,
        ..config(&dir, &clock, sink, registry.clone(), None)
    };
    let (withdrawals, _signed) = mpsc::unbounded_channel();
    let mut seq =
        Sequencer::recover(cfg, Arc::new(EnclaveKey::test_key()), broadcast::channel(16).0, withdrawals).unwrap();
    let recovered: Vec<u64> = seq.take_recovery_checkpoints().iter().map(|work| work.checkpoint.seq).collect();
    assert_eq!(recovered, seqs(&links), "the accepted link as the anchor, then the two the vault lacks");
    let registered: Vec<u64> = registry.lock().unwrap().range(links[0].seq + 1..).map(|(seq, _)| *seq).collect();
    assert_eq!(registered, seqs(&links[1..]), "on their way to the vault");
    seq.trust(sample_around(clock.as_ref())).unwrap();
    seq.checkpoint_status(Some(links[0].seq), Some(Health::Healthy)).unwrap();

    for _ in 0..CAP {
        seq.sequence(Command::Tick).unwrap().unwrap();
    }
    let next = queued.try_recv().expect("the next link").checkpoint;
    assert_eq!((next.seq, next.parent.unwrap().seq), (links[2].seq + CAP, links[2].seq), "it extends the chain");
    assert!(queued.try_recv().is_err());
    let signed: Vec<u64> = log_entries(&dir)
        .into_iter()
        .filter_map(|entry| match entry {
            LogEntry::Checkpoint(checkpoint) if checkpoint.seq > anchor => Some(checkpoint.seq),
            _ => None,
        })
        .collect();
    assert_eq!(signed, seqs(&links).into_iter().chain([next.seq]).collect::<Vec<_>>(), "nothing is signed twice");
}

#[test]
fn a_refused_handover_leaves_the_checkpoint_closing_an_interval_waiting_for_a_member() {
    let mut node = capped(Node::new("interval-handover"));
    let due = node.anchor.seq + CAP;
    let members = crate::liveness::Gate::default();
    members.confirm(node.anchor.seq);
    let mut publisher = Publisher::for_test(watch::channel(Head::default()).0, Default::default());
    publisher.gate = members.clone();
    node.seq.log_heads = Some(publisher);
    for _ in 0..CAP {
        node.seq.sequence(Command::Tick).unwrap().unwrap();
    }
    assert_eq!(node.seq.last_seq(), Some(due));
    assert!(node.queued.try_recv().is_err(), "the link waits for a member to confirm its seq");

    // A handover joins the wait and is refused once its own wait runs out, past `HANDOVER_WAIT`.
    assert!(matches!(node.seq.handover_checkpoint().unwrap(), HandoverGate::Waiting));
    let (reply, answer) = oneshot::channel();
    node.seq.park_handover(reply);
    std::thread::sleep(Duration::from_millis(400));
    assert!(node.seq.admitted_handover().is_none());
    assert!(answer.blocking_recv().unwrap().is_err(), "the handover is refused");
    assert!(node.seq.sequence(Command::Tick).unwrap().is_none(), "nothing is stamped past the link's seq");

    members.confirm(due);
    node.seq.release_waiting_checkpoint().unwrap();
    assert_eq!(node.queued.try_recv().expect("the link, once a member confirms its seq").checkpoint.seq, due);
}

// ── Helpers ──

/// `node` under the store's cap of `CAP`, with no periodic cadence, so only an interval signs a checkpoint.
pub(super) fn capped(mut node: Node) -> Node {
    node.seq.checkpoint_every = u64::MAX;
    let gate = node.seq.gate.as_mut().unwrap();
    assert_eq!(gate.parent.seq, node.anchor.seq, "the intervals count from the final anchor");
    gate.max_interval = Some(CAP);
    assert_eq!(node.seq.last_seq(), Some(node.anchor.seq), "the anchor is the last command's");
    node
}

/// Sequences `intervals` intervals' commands with nothing becoming final, and returns the checkpoints they signed.
fn delay(node: &mut Node, intervals: u64) -> Vec<Checkpoint> {
    let mut signed = Vec::new();
    for _ in 0..intervals * CAP {
        node.seq.sequence(Command::Tick).unwrap().unwrap();
        signed.extend(std::iter::from_fn(|| node.queued.try_recv().ok()).map(|work| work.checkpoint));
    }
    signed
}

/// The seqs of the checkpoints waiting in the gate for the worker's queue, oldest first.
fn waiting(node: &Node) -> Vec<u64> {
    node.seq.gate.as_ref().unwrap().unqueued.iter().map(|work| work.checkpoint.seq).collect()
}

/// The seq of the checkpoint the worker takes next.
fn take(node: &mut Node) -> u64 {
    node.queued.try_recv().expect("a checkpoint in the worker's queue").checkpoint.seq
}

fn seqs(checkpoints: &[Checkpoint]) -> Vec<u64> {
    checkpoints.iter().map(|checkpoint| checkpoint.seq).collect()
}
