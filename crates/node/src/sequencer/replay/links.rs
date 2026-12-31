//! The interval links a replay takes for a checkpoint chain that lacks them.
//!
//! The vault's checkpoint store refuses a checkpoint more than its cap of commands past the latest checkpoint it holds.
//! The node writes a link at each boundary, but a crash between a boundary's command and its checkpoint entry, or a
//! checkpoint withheld there, leaves the boundary with none. Every later checkpoint then passes the cap. A replay of the
//! log from a daily snapshot rebuilds the missing links: as it passes each boundary after the chain's last link, it
//! takes what a checkpoint entry there would hold. The rebuild signs them over one another and the gate logs them as
//! `link` entries after the commands since their seqs (`checkpoints::rebuild`), which every replay then applies
//! (`apply_link`).

use anyhow::{bail, ensure};
use engine_core::eip712::B256;
use engine_core::types::AccountId;

use crate::checkpoints::Work;
use crate::log::{Assignment, CheckpointParent, CheckpointV3};
use crate::sequencer::replay::Replay;

/// The links a replay takes: one every `max` commands after `anchor`, the last link of the chain, through `through`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LinkPlan {
    pub anchor: CheckpointParent,
    pub max: u64,
    pub through: u64,
    /// The signer epoch the links sign: the epoch of the key that signs them now, as the store refuses a past one.
    pub epoch: u64,
    /// The release and generation of the keys in use, and of the sealed keys, for each link's assignment
    /// (`Assignment::of`).
    pub keys: Option<(B256, u64)>,
    pub sealed: Option<(B256, u64)>,
}

impl LinkPlan {
    /// The seqs of the links the plan takes, oldest first: each is `max` commands after the one before it, the first
    /// after the anchor, and none past `through`.
    pub(crate) fn boundaries(&self) -> impl Iterator<Item = u64> + '_ {
        let max = self.max.max(1);
        (1..).map(move |n| self.anchor.seq + n * max).take_while(move |seq| *seq <= self.through)
    }
}

/// A link a replay took at its boundary, before it is signed: the checkpoint's seq and root, its parent, its v3 fields,
/// and the custody work a checkpoint there captures, whose checkpoint the signing fills in.
#[derive(Clone, Debug)]
pub(crate) struct TakenLink {
    pub seq: u64,
    pub root: [u8; 32],
    pub parent: CheckpointParent,
    pub v3: CheckpointV3,
    pub work: Work,
}

/// A replay's progress through a plan: the parent of the next link, the next boundary, and the links taken.
#[derive(Debug)]
pub(super) struct Taking {
    plan: LinkPlan,
    parent: CheckpointParent,
    next: Option<u64>,
    anchored: bool,
    taken: Vec<TakenLink>,
    /// The command prefix after the command at `plan.through`, once the replay has applied it.
    through: Option<B256>,
}

impl Taking {
    /// A replay's start on `plan`, from a replay that has applied `applied` commands.
    pub(super) fn new(plan: LinkPlan, applied: u64) -> Self {
        let next = plan.boundaries().next();
        // A replay that starts right after the anchor, from a snapshot at it, took the anchor's state from the
        // snapshot, whose root its start checked.
        let anchored = applied == plan.anchor.seq + 1;
        Self { plan, parent: plan.anchor, next, anchored, taken: Vec::new(), through: None }
    }

    /// Whether every link of the plan is taken.
    pub(super) fn done(&self) -> bool {
        self.anchored && self.next.is_none()
    }

    /// The links taken, oldest first.
    pub(super) fn into_taken(self) -> Vec<TakenLink> {
        self.taken
    }
}

impl Replay {
    /// Has this replay take the links of `plan` as it applies the commands at their boundaries (`links`).
    pub(in crate::sequencer) fn taking_links(&mut self, plan: LinkPlan) {
        let taking = Taking::new(plan, self.commands);
        if taking.anchored {
            self.points.keep(plan.anchor.seq, B256::from(self.command_prefix));
        }
        self.taking = Some(taking);
    }

    /// Whether the replay has taken every link of its plan, so the log after the last need not be read.
    pub(in crate::sequencer) fn links_taken(&self) -> bool {
        self.taking.as_ref().is_some_and(Taking::done)
    }

    /// Whether the replay has applied the plan's last command, through which the rebuild reads.
    pub(in crate::sequencer) fn reached_through(&self) -> bool {
        self.through_prefix().is_some()
    }

    /// The command prefix after the plan's last command, once the replay has applied it.
    pub(in crate::sequencer) fn through_prefix(&self) -> Option<B256> {
        self.taking.as_ref().and_then(|taking| taking.through)
    }

    /// The links the replay took, oldest first.
    pub(in crate::sequencer) fn take_links(&mut self) -> Vec<TakenLink> {
        self.taking.take().map(Taking::into_taken).unwrap_or_default()
    }

    /// Takes what the plan needs after the command at `seq`: at the anchor, its prefix, once the state's root is the
    /// anchor's; at a boundary, a link over the last link or the anchor.
    /// Error cases:
    /// - the replay does not reach the anchor's root, or passes a boundary before the anchor
    /// - the points since the link's parent cannot be computed
    pub(super) fn take_link(&mut self, seq: u64) -> anyhow::Result<()> {
        let Some(mut taking) = self.taking.take() else { return Ok(()) };
        let prefix = B256::from(self.command_prefix);
        let plan = taking.plan;
        // A tree on the replay's root thread comes back to the engine before a root is read from it.
        if seq == plan.anchor.seq || taking.next == Some(seq) {
            self.roots.take_back(&mut self.engine)?;
        }
        if seq == plan.anchor.seq {
            let root = B256::from(self.engine.state_root());
            ensure!(
                root == plan.anchor.root,
                "the log replays to root {root} at seq {seq}, not the anchor's {}",
                plan.anchor.root
            );
            self.points.keep(seq, prefix);
            taking.anchored = true;
        }
        if taking.next == Some(seq) {
            ensure!(taking.anchored, "the replay passed the link at seq {seq} before the anchor");
            let root = self.engine.state_root();
            let points = self.points.root(taking.parent, seq, prefix, |at| self.prefix_ring.prefix_at(at))?;
            self.points.keep(seq, prefix);
            let v3 = CheckpointV3 {
                prefix,
                stamp: u64::try_from(self.engine.now()).unwrap_or_default(),
                inputs: self.engine.inputs_digest(),
                epoch: plan.epoch,
                assignment: Assignment::of(&self.engine, plan.keys, plan.sealed),
                seal_link: self.tip_link,
                points,
            };
            // The signing puts the signed checkpoint in the work's place.
            let unsigned = crate::log::Checkpoint {
                parent: Some(taking.parent),
                seq,
                root: format!("0x{}", hex::encode(root)),
                signature: String::new(),
                pq_signature: None,
                signer: String::new(),
                domain: None,
                deferred_withdrawals: false,
                v3: Some(v3),
            };
            let work = Work::capture(unsigned, self.accounting, &self.engine);
            let parent = taking.parent;
            taking.taken.push(TakenLink { seq, root, parent, v3, work });
            taking.parent = CheckpointParent { has_checkpoint: true, seq, root: B256::from(root) };
            taking.next = plan.boundaries().find(|boundary| *boundary > seq);
        }
        if seq == plan.through {
            taking.through = Some(prefix);
        }
        self.taking = Some(taking);
        Ok(())
    }
}

impl Replay {
    /// Applies a rebuilt interval link, which the log holds after the commands since its seq
    /// (`checkpoints::rebuild`). Its signature and signer are checked as a checkpoint's. So is its prefix, while the
    /// replay still holds the prefix at its seq, and its root when its seq is the last command's. The replay keeps
    /// its prefix, as the points of the checkpoint after it start there; a link is no point, so no counter starts
    /// again. A recovery takes it as outstanding work when it extends the anchor or an outstanding checkpoint.
    /// Error cases:
    /// - the link is no v3 checkpoint, or its seq is past the last command's
    /// - its signature, domain or signer fails its check, or its prefix or root differs from the replay's
    pub(super) fn apply_link(&mut self, work: &Work) -> anyhow::Result<()> {
        let cp = &work.checkpoint;
        let (Some(parent), Some(v3)) = (cp.parent, cp.v3.as_ref()) else {
            bail!("the interval link at seq {} is no v3 checkpoint", cp.seq)
        };
        let last = self.engine.last_seq();
        ensure!(
            last.is_some_and(|last| cp.seq <= last),
            "the interval link at seq {} comes before its command, after seq {last:?}",
            cp.seq
        );
        crate::checkpoints::signature::verify_with_domain(cp, &self.engine, self.domain)?;
        let signer: AccountId = cp.signer.parse()?;
        if let Some(attested) = &self.attested {
            ensure!(
                attested.contains(&signer),
                "interval link signer {signer} at seq {} has no verified attestation",
                cp.seq
            );
        }
        if self.trusted_signer.is_some_and(|trusted| trusted != signer) {
            match self.authorities.get(&cp.seq) {
                Some(authority) => authority.verify(cp)?,
                None => bail!("interval link signer differs from trusted recovery authority"),
            }
        }
        let at_tip = last == Some(cp.seq);
        let held = if at_tip { Some(B256::from(self.command_prefix)) } else { self.prefix_ring.prefix_at(cp.seq) };
        if let Some(held) = held.filter(|_| self.holds_prefix()) {
            ensure!(v3.prefix == held, "interval link {} signs prefix {}, the replay's is {held}", cp.seq, v3.prefix);
        }
        if at_tip {
            self.roots.take_back(&mut self.engine)?;
            let root = B256::from(self.engine.state_root());
            ensure!(
                cp.root == root.to_string(),
                "interval link {} signs root {}, the replay's is {root}",
                cp.seq,
                cp.root
            );
        }
        self.points.keep(cp.seq, v3.prefix);
        // A recovery takes the link as it takes a checkpoint entry over the anchor or an outstanding checkpoint.
        if let Some(origin) = self.recovery_origin
            && (!origin.has_checkpoint || cp.seq > origin.seq)
        {
            let extends = parent == origin
                || self.recovery_work.iter().any(|outstanding| {
                    (outstanding.checkpoint.seq, &outstanding.checkpoint.root) == (parent.seq, &parent.root.to_string())
                });
            if extends {
                self.recovery_work.push(work.clone());
                self.recovery_parent =
                    Some(CheckpointParent { has_checkpoint: true, seq: cp.seq, root: cp.root.parse()? });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
