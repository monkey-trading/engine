//! The fallback chain through a posting delay: a paced checkpoint P signed as posting stops goes stale, the links
//! counted from the last final checkpoint post instead, oldest first, then a fresh checkpoint, and a withdrawal
//! approved meanwhile is authorized against a checkpoint of the posted chain; P accepted late drops the fallback
//! chain; and a restart resumes both chains.

use std::collections::VecDeque;

use super::hold_back::{Node, config};
use super::interval::{CAP, capped};
use super::*;
use crate::checkpoints::{Dead, Registry, Work};
use crate::log::{Checkpoint, CheckpointParent, LogEntry};
use crate::sequencer::SequencerConfig;
use crate::sequencer::checkpoints::chains::{Chains, as_parent};
use crate::test_support::sample_around;

#[test]
fn a_stale_first_checkpoint_leaves_the_fallback_chain_to_post_and_a_withdrawal_is_paid_on_it() {
    let (mut node, p) = paced(capped(Node::new("fallback-outage")));
    let a = node.anchor.seq;
    // A withdrawal approved during the delay waits for a checkpoint to prove it.
    node.seq.sequence(withdraw(1)).unwrap().unwrap();
    let mut signed = vec![p.clone()];
    signed.extend(through(&mut node, a + 3 * CAP));
    assert_eq!(
        heads(&signed),
        [
            (a + 1, a),
            (a + CAP, a),
            (a + 1 + CAP, a + 1),
            (a + 2 * CAP, a + CAP),
            (a + 1 + 2 * CAP, a + 1 + CAP),
            (a + 3 * CAP, a + 2 * CAP)
        ],
        "P's chain and the fallback chain, interleaved"
    );
    assert_eq!(proof_seq(&node), Some(a + 1 + CAP), "the approval is proved on the main chain");

    // P is past the stamp bound: the worker supersedes it, and the main chain moves onto the fallback chain.
    node.seq.checkpoint_superseded(&p.checkpoint, None).unwrap();
    let gate = node.seq.gate.as_ref().unwrap();
    assert_eq!(gate.parent, parent(&signed[5]));
    assert_eq!(gate.chains.secure, parent(&signed[5]));
    let registered: Vec<u64> =
        gate.registry.as_ref().unwrap().lock().unwrap().range(a + 1..).map(|(seq, _)| *seq).collect();
    assert_eq!(registered, [a + CAP, a + 2 * CAP, a + 3 * CAP], "what was signed over P is dropped");
    assert_eq!(proof_seq(&node), None, "the approval's proof on P's chain is dropped");
    let fresh = through(&mut node, a + 3 * CAP + 1).pop().expect("a fresh checkpoint after the move").checkpoint;
    assert_eq!(fresh.parent, Some(parent(&signed[5])), "over the fallback chain's tip");
    assert_eq!(proof_seq(&node), Some(fresh.seq), "the approval is proved again on the chain that posts");

    // The worker drops P and what is over it, so it posts the fallback links oldest first, then the fresh one.
    let mut queued: VecDeque<Work> = signed.into_iter().chain([work(&node, &fresh)]).collect();
    let mut dead = Dead::default();
    dead.kill(&p.checkpoint);
    queued.retain(|work| !dead.takes(work));
    let posted: Vec<Checkpoint> = queued.into_iter().map(|work| work.checkpoint).collect();
    assert_eq!(posted.iter().map(|cp| cp.seq).collect::<Vec<_>>(), [a + CAP, a + 2 * CAP, a + 3 * CAP, fresh.seq]);
    for checkpoint in &posted {
        node.final_at(checkpoint);
    }
    node.seq.flush().unwrap();
    let authorization = log_entries(&node.dir)
        .into_iter()
        .find_map(|entry| match entry {
            LogEntry::Withdrawal(withdrawal) => withdrawal.authorization,
            _ => None,
        })
        .expect("the withdrawal is authorized once the chain is final");
    assert_eq!(
        (authorization.checkpoint_seq, authorization.checkpoint_root.to_string()),
        (fresh.seq, fresh.root.clone())
    );
    let payout = node.seq.gate.as_ref().unwrap().payouts.values().next().unwrap();
    let proof = payout.proof.as_ref().expect("the proof the authorization names");
    assert!(proof.verify(fresh.root.parse().unwrap()), "the approval proves against the posted checkpoint's root");
}

#[test]
fn p_accepted_late_drops_the_fallback_chain() {
    let (mut node, p) = paced(capped(Node::new("fallback-accepted")));
    let a = node.anchor.seq;
    let signed = through(&mut node, a + 2 * CAP);
    assert_eq!(heads(&signed), [(a + CAP, a), (a + 1 + CAP, a + 1), (a + 2 * CAP, a + CAP)]);
    node.final_at(&p.checkpoint);
    let gate = node.seq.gate.as_ref().unwrap();
    assert!(gate.chains.fallback.is_empty(), "the fallback chain is dropped");
    assert_eq!((gate.chains.secure, gate.parent), (parent(&signed[1]), parent(&signed[1])), "P's full link is safe");
    let registered: Vec<u64> =
        gate.registry.as_ref().unwrap().lock().unwrap().range(a + 1..).map(|(seq, _)| *seq).collect();
    assert_eq!(registered, [a + 1, a + 1 + CAP]);
    // The worker drops the fallback links the same way.
    let mut dead = Dead::default();
    dead.off_chain(&p.checkpoint, &signed);
    assert_eq!(signed.iter().map(|work| dead.holds(work)).collect::<Vec<_>>(), [true, false, true]);
    // With P's chain safe, no fallback link is due.
    let later = through(&mut node, a + 1 + 3 * CAP);
    assert_eq!(heads(&later), [(a + 1 + 2 * CAP, a + 1 + CAP), (a + 1 + 3 * CAP, a + 1 + 2 * CAP)]);
}

#[test]
fn a_restart_resumes_both_chains() {
    let (mut node, p) = paced(capped(Node::new("fallback-restart")));
    let a = node.anchor.seq;
    let signed = through(&mut node, a + 2 * CAP);
    node.seq.flush().unwrap();
    let Node { seq, dir, clock, anchor, .. } = node;
    drop(seq);
    let (sink, _queued) = mpsc::channel(64);
    let anchor = CheckpointParent { has_checkpoint: true, seq: anchor.seq, root: anchor.root.parse().unwrap() };
    let cfg = SequencerConfig {
        checkpoint_parent: anchor,
        checkpoint_max_interval: Some(CAP),
        checkpoint_every: u64::MAX,
        ..config(&dir, &clock, sink, Registry::default(), None)
    };
    let (withdrawals, _signed) = mpsc::unbounded_channel();
    let mut seq =
        Sequencer::recover(cfg, Arc::new(EnclaveKey::test_key()), broadcast::channel(16).0, withdrawals).unwrap();
    let recovered: Vec<u64> = seq.take_recovery_checkpoints().iter().map(|work| work.checkpoint.seq).collect();
    assert_eq!(recovered, [a, a + 1, a + CAP, a + 1 + CAP, a + 2 * CAP], "the anchor, then both chains");
    let gate = seq.gate.as_ref().unwrap();
    assert_eq!(gate.parent, parent(&signed[1]), "the main chain's tip");
    let mut chains = Chains::new(anchor);
    chains.fallback = vec![parent(&signed[0]), parent(&signed[2])];
    assert_eq!(gate.chains, chains);
    seq.trust(sample_around(clock.as_ref())).unwrap();
    seq.checkpoint_superseded(&p.checkpoint, None).unwrap();
    assert_eq!(seq.gate.as_ref().unwrap().parent, parent(&signed[2]), "a stale P moves it onto the fallback chain");
}

// ── Helpers ──

/// `node` with a paced checkpoint P signed over its final anchor, as posting stops, and P's work.
fn paced(mut node: Node) -> (Node, Work) {
    node.seq.checkpoint_every = 1;
    node.seq.sequence(Command::Tick).unwrap().unwrap();
    node.seq.checkpoint_every = u64::MAX;
    let p = node.queued.try_recv().expect("P");
    assert_eq!(p.checkpoint.parent.map(|parent| parent.seq), Some(node.anchor.seq));
    (node, p)
}

/// Ticks until the last seq is `seq`, with nothing final, returning the work of the checkpoints signed.
fn through(node: &mut Node, seq: u64) -> Vec<Work> {
    let mut signed = Vec::new();
    while node.seq.last_seq() < Some(seq) {
        node.seq.sequence(Command::Tick).unwrap().unwrap();
        signed.extend(std::iter::from_fn(|| node.queued.try_recv().ok()));
    }
    signed
}

/// Each checkpoint's seq and its parent's.
fn heads(works: &[Work]) -> Vec<(u64, u64)> {
    works.iter().map(|work| (work.checkpoint.seq, work.checkpoint.parent.unwrap().seq)).collect()
}

fn parent(work: &Work) -> CheckpointParent {
    as_parent(&work.checkpoint).unwrap()
}

/// The checkpoint the one pending approval is proved at.
fn proof_seq(node: &Node) -> Option<u64> {
    let gate = node.seq.gate.as_ref().unwrap();
    gate.payouts.values().next().and_then(|payout| payout.proof.as_ref()).map(|proof| proof.seq)
}

/// `checkpoint`'s work, as the worker takes it.
fn work(node: &Node, checkpoint: &Checkpoint) -> Work {
    Work::capture(checkpoint.clone(), node.seq.accounting, &node.seq.engine)
}
