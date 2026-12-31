//! The checkpoints a recovery resumes, sorted out of every checkpoint the log holds after the vault's finalized one
//! into the main chain and the fallback chain beside it, as the gate wrote them (`checkpoints::chains`).
//!
//! A checkpoint over the main chain's tip extends it. One over the fallback chain's tip, or over `Chains::secure`
//! before the fallback chain's first link, while the main chain has a checkpoint past `secure`, that covers exactly
//! the cap is a fallback link. One over the fallback chain's tip covering fewer is the main chain's move onto it,
//! which drops the main checkpoints past `secure`; one over an earlier main checkpoint is the next after a
//! superseded one, which drops those after its parent. A checkpoint entry the log lacks that a gap's edge proved
//! extends the main chain where it stands, and a replacement may name it. A checkpoint over one the log holds on no
//! chain, or one before the anchor, was dropped as dead, and so are those over it. The gate writes the first
//! checkpoint after a move at once, covering fewer commands than the cap (`Chains::marker_due`); one it could not
//! write before an interval closed leaves the move reading as a fallback link, which a restart then resumes beside
//! the chain it left, a case the gate's rebuild of the missing links closes (`checkpoints::rebuild`). A rebuilt link
//! the log holds is outstanding work as a checkpoint entry is (`replay::links`).

use anyhow::ensure;
use engine_core::types::AccountId;
use tracing::debug;

use crate::checkpoints::Work;
use crate::log::CheckpointParent;
use crate::sequencer::Sequencer;
use crate::sequencer::checkpoints::chains::{Chains, as_parent};

/// What a recovery resumes: the live checkpoints after the anchor in seq order, the main chain's tip and the chains.
pub(in crate::sequencer) struct Resumed {
    pub work: Vec<Work>,
    pub tip: CheckpointParent,
    pub chains: Chains,
}

/// Sorts `outstanding`, the checkpoints after `anchor` in log order the replay took, with `proved`, those after it whose
/// entries the log lacks that a gap's edge proved, each extending the main chain where it stands, under an interval cap
/// of `max`, `None` with no checkpoint store or one deployed before the cap.
/// Error cases:
/// - a root is not hex, or a checkpoint supersedes another key's
pub(in crate::sequencer) fn resume(
    anchor: CheckpointParent,
    outstanding: &[Work],
    proved: &[CheckpointParent],
    max: Option<u64>,
) -> anyhow::Result<Resumed> {
    let proved = proved.iter().filter(|proved| !anchor.has_checkpoint || proved.seq > anchor.seq);
    let mut entries: Vec<(CheckpointParent, Option<&Work>)> = proved.map(|proved| (*proved, None)).collect();
    for work in outstanding.iter().filter(|work| work.checkpoint.parent.is_some()) {
        entries.push((as_parent(&work.checkpoint)?, Some(work)));
    }
    entries.sort_by_key(|(signed, _)| signed.seq);
    // The main chain after the anchor, each with its work but a proved one's, and the fallback chain's work.
    let (mut main, mut fallback) = (Vec::<(CheckpointParent, Option<Work>)>::new(), Vec::<Work>::new());
    let (mut tip, mut chains) = (anchor, Chains::new(anchor));
    for (signed, work) in entries {
        let Some(work) = work else {
            chains.extend_main(tip, signed, max.unwrap_or(0));
            main.push((signed, None));
            tip = signed;
            continue;
        };
        let parent = work.checkpoint.parent.expect("only a checkpoint naming its parent is sorted");
        // One past the cap from its parent, as a release before the rebuilt links signed, the store refuses for good:
        // it extends no chain, and drops none of the links rebuilt over its parent.
        if max.is_some_and(|max| parent.interval_to(signed.seq).is_some_and(|interval| interval > max)) {
            debug!(seq = signed.seq, "a checkpoint past the store's cap is not resumed");
            continue;
        }
        let full = max.is_some() && parent.interval_to(signed.seq) == max;
        if parent == tip {
            chains.extend_main(tip, signed, max.unwrap_or(0));
        } else if full && parent == chains.tip() && tip != chains.secure {
            chains.fallback.push(signed);
            fallback.push(work.clone());
            continue;
        } else if chains.fallback.last() == Some(&parent) {
            main.retain(|(link, _)| link.seq <= chains.secure.seq);
            main.extend(
                fallback.drain(..).map(|work| (as_parent(&work.checkpoint).expect("sorted above"), Some(work))),
            );
            chains = Chains::new(parent);
            chains.extend_main(parent, signed, max.unwrap_or(0));
        } else if parent == anchor || main.iter().any(|(link, _)| *link == parent) {
            let signer = work.checkpoint.signer.parse::<AccountId>()?;
            let dropped = main.iter().filter_map(|(link, work)| work.as_ref().filter(|_| link.seq > parent.seq));
            let own = dropped.into_iter().all(|work| work.checkpoint.signer.parse::<AccountId>().ok() == Some(signer));
            ensure!(own, "outstanding checkpoint supersedes another key's");
            main.retain(|(link, _)| link.seq <= parent.seq);
            if parent.seq < chains.secure.seq {
                (chains, fallback) = (Chains::new(parent), Vec::new());
            }
            chains.extend_main(parent, signed, max.unwrap_or(0));
        } else {
            debug!(seq = signed.seq, "a checkpoint on no live chain is not resumed");
            continue;
        }
        main.push((signed, Some(work.clone())));
        tip = signed;
    }
    let mut work: Vec<Work> = main.into_iter().filter_map(|(_, work)| work).chain(fallback).collect();
    work.sort_by_key(|work| work.checkpoint.seq);
    Ok(Resumed { work, tip, chains })
}

impl Sequencer {
    /// Resumes the checkpoints `resumed` holds after the anchor `anchor_work`: the gate's chains, its parent the main
    /// chain's tip, and every one registered and handed to the worker in seq order, before the chain is extended. In
    /// particular an unmined child remains a live commitment even while latest equals finalized.
    /// Error cases:
    /// - the checkpoint work registry is poisoned
    pub(super) fn resume_checkpoints(&mut self, anchor_work: Option<Work>, resumed: Resumed) -> anyhow::Result<()> {
        let Some(gate) = &mut self.gate else { return Ok(()) };
        (gate.parent, gate.chains) = (resumed.tip, resumed.chains);
        if let Some(registry) = &gate.registry {
            let mut registry = registry.lock().map_err(|_| anyhow::anyhow!("checkpoint work registry is poisoned"))?;
            registry.extend(anchor_work.iter().chain(&resumed.work).map(|work| (work.checkpoint.seq, work.clone())));
        }
        gate.recovery = anchor_work.into_iter().chain(resumed.work).collect();
        Ok(())
    }
}

#[cfg(test)]
mod tests;
