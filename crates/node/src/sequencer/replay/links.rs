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
use engine_core::command::Command;
use engine_core::eip712::B256;
use engine_core::inputs::InputSource;
use engine_core::types::AccountId;

use crate::checkpoints::Work;
use crate::log::{Assignment, CheckpointParent, CheckpointV3};
use crate::sequencer::InputHold;
use crate::sequencer::replay::Replay;

/// The links a replay takes: one every `max` commands after `anchor`, the main chain's last checkpoint, through
/// `through` at least, and on through every boundary the replay passes after it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LinkPlan {
    pub anchor: CheckpointParent,
    pub max: u64,
    pub through: u64,
    /// The signer epoch the links sign: the current epoch of the key that signs them. The store refuses a past epoch.
    pub epoch: u64,
    /// The assignment the links sign: the engine's assignment when they are signed, under the keys that sign them. A
    /// fault in a link then names the member that holds those keys.
    pub assignment: Assignment,
}

impl LinkPlan {
    /// The seq of the plan's first link, past `through` or not: one cap after the anchor. With no anchor, the first link
    /// covers the log's first `max` commands, as the store counts them (`CheckpointParent::interval_to`). Each later link
    /// covers `max` commands after the one before it.
    pub(crate) fn first(&self) -> u64 {
        let max = self.max.max(1);
        if self.anchor.has_checkpoint { self.anchor.seq + max } else { max - 1 }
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
    /// What the replay saw of the vault's deposits the link leaves uncounted, while the vault is counted.
    pub vault: Option<Uncounted>,
    /// What the replay saw of the events of the other counted contracts the link leaves uncounted.
    pub chain: Vec<ChainUncounted>,
}

/// The first event a link leaves out of a chain contract's count: `count` is the contract's count at the link's seq,
/// and `oldest` the emission time in seconds of the event at index `count + 1`, once a mirrored command after the
/// link's seq names it. While none has, the live staking frontier's time bounds it
/// (`checkpoints::rebuild::chain_held`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct ChainUncounted {
    pub source: InputSource,
    pub count: u64,
    pub oldest: Option<u64>,
}

/// The vault's deposits a link's state leaves uncounted, as far as the replay saw them. `count` is the vault's input
/// counter's count at the link's seq. `oldest` is the earliest emission time, in seconds, among the receipts at deposit
/// ids from that count up, in any state from the link's seq to the last command the replay read. The frontier covers
/// only a recorded receipt, so a receipt it covered in that span is among them. `checkpoints::rebuild` adds the live
/// state's receipts.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Uncounted {
    pub count: u64,
    pub oldest: Option<u64>,
}

/// A replay's progress through a plan: the parent of the next link, the next boundary, and the links taken.
#[derive(Debug)]
pub(super) struct Taking {
    plan: LinkPlan,
    /// What holds a checkpoint near the input proof's allowed lag, which a link is held to as the gate holds a
    /// checkpoint (`checkpoints::inputs`).
    inputs: InputHold,
    parent: CheckpointParent,
    next: Option<u64>,
    anchored: bool,
    taken: Vec<TakenLink>,
    /// The command prefix after the command at `plan.through`, once the replay has applied it.
    through: Option<B256>,
    /// The last command the replay applied.
    last: Option<LastRead>,
    /// The keys whose links the replay applies. A rebuild's replay pins no signer. A link another key signed may name a
    /// prefix the replay cannot check. Applied, it would keep that prefix at the seq where the replay takes a link of
    /// its own, and the points of the next link it takes would start from it (`apply_link`).
    signers: std::collections::BTreeSet<AccountId>,
}

/// The last command a replay applied: its seq, the command prefix after it, and the vault's input counter's count there.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LastRead {
    pub seq: u64,
    pub prefix: B256,
    pub vault_count: Option<u64>,
}

impl Taking {
    /// A replay's start on `plan`, from a replay that has applied `applied` commands.
    pub(super) fn new(plan: LinkPlan, inputs: InputHold, applied: u64) -> Self {
        let next = Some(plan.first());
        // A replay that starts right after the anchor, from a snapshot at it, took the anchor's state from the
        // snapshot, whose root its start checked; with no anchor, the log's start is it.
        let anchored = !plan.anchor.has_checkpoint || applied == plan.anchor.seq + 1;
        let (taken, signers) = (Vec::new(), Default::default());
        Self { plan, inputs, parent: plan.anchor, next, anchored, taken, through: None, last: None, signers }
    }

    /// Whether every link the plan requires is taken.
    pub(super) fn done(&self) -> bool {
        self.anchored && self.next.is_none_or(|next| next > self.plan.through)
    }

    /// The links taken, oldest first.
    pub(super) fn into_taken(self) -> Vec<TakenLink> {
        self.taken
    }
}

impl Replay {
    /// Has this replay take the links of `plan` as it applies the commands at their boundaries (`links`). Each link is
    /// held to `inputs`, the same hold the gate applies to a checkpoint. The replay passes over a link the log holds
    /// that none of `signers` signed.
    pub(in crate::sequencer) fn taking_links(
        &mut self,
        plan: LinkPlan,
        inputs: InputHold,
        signers: std::collections::BTreeSet<AccountId>,
    ) {
        let mut taking = Taking::new(plan, inputs, self.commands);
        taking.signers = signers;
        if taking.anchored && plan.anchor.has_checkpoint {
            self.points.keep(plan.anchor.seq, B256::from(self.command_prefix));
        }
        self.taking = Some(Box::new(taking));
    }

    /// Whether the replay has taken every link of its plan, so the log after the last need not be read.
    pub(in crate::sequencer) fn links_taken(&self) -> bool {
        self.taking.as_deref().is_some_and(Taking::done)
    }

    /// Whether the replay has applied the plan's last command, through which the rebuild reads.
    pub(in crate::sequencer) fn reached_through(&self) -> bool {
        self.through_prefix().is_some()
    }

    /// The command prefix after the plan's last command, once the replay has applied it.
    pub(in crate::sequencer) fn through_prefix(&self) -> Option<B256> {
        self.taking.as_ref().and_then(|taking| taking.through)
    }

    /// The links the replay took, oldest first, and the last command it applied.
    pub(in crate::sequencer) fn take_links(&mut self) -> (Vec<TakenLink>, Option<LastRead>) {
        let Some(taking) = self.taking.take() else { return (Vec::new(), None) };
        let last = taking.last;
        (taking.into_taken(), last)
    }

    /// Notes what the plan needs after the command at `seq`. At the anchor, the state's root must be the anchor's, and
    /// the replay keeps the prefix there. At a boundary, the replay notes a link over the last link or the anchor. The
    /// gate must be able to sign a checkpoint there: its deposit accounting can be captured, and no input counter it
    /// holds could be proven stale (`checkpoints::inputs`).
    /// Error cases:
    /// - the replay does not reach the anchor's root, or passes a boundary before the anchor
    /// - the state at a boundary is one the gate withholds a checkpoint of, or its points cannot be computed
    pub(super) fn take_link(&mut self, seq: u64, cmd: &Command) -> anyhow::Result<()> {
        let Some(mut taking) = self.taking.take() else { return Ok(()) };
        let prefix = B256::from(self.command_prefix);
        let plan = taking.plan;
        // A state after a link's seq may hold a receipt the link leaves uncounted, which a frontier covers before the
        // gate reads the live state.
        for vault in taking.taken.iter_mut().filter_map(|link| link.vault.as_mut()) {
            let oldest = self.engine.oldest_deposit_from(vault.count);
            vault.oldest = vault.oldest.into_iter().chain(oldest).min();
        }
        // The first event of a chain contract a link leaves out, which a command after the link's seq mirrors.
        if let Some((source, Some(input), _)) = cmd.mirrored_input() {
            for chain in taking.taken.iter_mut().flat_map(|link| link.chain.iter_mut()) {
                if chain.source == source && chain.oldest.is_none() && input.index == chain.count.saturating_add(1) {
                    chain.oldest = Some(input.time);
                }
            }
        }
        // A tree on the replay's root thread comes back to the engine before a root is read from it.
        let at_anchor = plan.anchor.has_checkpoint && seq == plan.anchor.seq;
        if at_anchor || taking.next == Some(seq) {
            self.roots.take_back(&mut self.engine)?;
        }
        if at_anchor {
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
            ensure!(
                Work::can_capture(self.accounting, &self.engine),
                "the link at seq {seq} would sign a custody prefix that awaits a canonical scan or a finalised frontier"
            );
            if let Some(why) = crate::sequencer::checkpoints::link_input_hold(&self.engine, &taking.inputs) {
                bail!("the link at seq {seq} would sign input counters a proof could strike: {why}");
            }
            let root = self.engine.state_root();
            let points = self.points.root(taking.parent, seq, prefix, |at| self.prefix_ring.prefix_at(at))?;
            self.points.keep(seq, prefix);
            let v3 = CheckpointV3 {
                prefix,
                stamp: u64::try_from(self.engine.now()).unwrap_or_default(),
                inputs: self.engine.inputs_digest(),
                epoch: plan.epoch,
                assignment: plan.assignment,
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
            let counter = self.engine.input_counters().and_then(|counters| counters.vault);
            let vault = counter.map(|counter| Uncounted {
                count: counter.count,
                oldest: self.engine.oldest_deposit_from(counter.count),
            });
            let chain = self.engine.input_counters().map_or_else(Vec::new, |counters| {
                InputSource::ALL[1..]
                    .iter()
                    .filter_map(|&source| {
                        Some(ChainUncounted { source, count: counters.get(source)?.count, oldest: None })
                    })
                    .collect()
            });
            taking.taken.push(TakenLink { seq, root, parent, v3, work, vault, chain });
            taking.parent = CheckpointParent { has_checkpoint: true, seq, root: B256::from(root) };
            taking.next = Some(seq + plan.max.max(1));
        }
        if seq == plan.through {
            taking.through = Some(prefix);
        }
        let counter = self.engine.input_counters().and_then(|counters| counters.vault);
        taking.last = Some(LastRead { seq, prefix, vault_count: counter.map(|counter| counter.count) });
        self.taking = Some(taking);
        Ok(())
    }
}

impl Replay {
    /// Applies a rebuilt interval link, which the log holds after the commands since its seq
    /// (`checkpoints::rebuild`).
    ///
    /// The replay checks the signature over the link's deposit accounting (`LinkEntry::verify`), its ML-DSA half under
    /// the key it holds the signer's seals to. It checks the checkpoint's signature and signer as it checks a checkpoint
    /// entry's. A link that a superseded key signed and the vault never accepted is passed over, as such a checkpoint
    /// entry is. So is a superseded key's copy of a link the vault took from a later key at the same seq and root
    /// (`replaced`). The replay checks the link's prefix while it still holds the prefix at the link's seq. It checks the
    /// root when the link's seq is the last command's.
    ///
    /// The replay keeps the link's prefix, from which the next checkpoint's points start. A link is no point, so no
    /// counter starts again. A recovery accepts the link as outstanding work when it extends the anchor or an
    /// outstanding checkpoint, and as its anchor when it is the vault's checkpoint the recovery goes on from.
    /// Error cases:
    /// - the link is no v3 checkpoint, or its seq is past the last command's
    /// - its signature, domain or signer fails its check, its ML-DSA key is not the signer's, or its prefix or root
    ///   differs from the replay's
    pub(super) fn apply_link(&mut self, link: &crate::log::LinkEntry) -> anyhow::Result<()> {
        let (work, cp) = (&link.work, &link.work.checkpoint);
        let signer: AccountId = cp.signer.parse()?;
        // A rebuild's replay applies only the links of the keys whose checkpoints the log holds.
        if self.taking.as_ref().is_some_and(|taking| !taking.signers.contains(&signer)) {
            return Ok(());
        }
        // The ML-DSA key the replay holds a seal of the signer's to: the identity it was given for the signer, a key or
        // its id, or the key a verified seal adopted. A replay given no identity checks the ML-DSA half of neither.
        link.verify(self.origin.cover().key_id(&signer))?;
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
        if let Some(attested) = &self.attested {
            ensure!(
                attested.contains(&signer),
                "interval link signer {signer} at seq {} has no verified attestation",
                cp.seq
            );
        }
        // A link a key the vault moved past signed and the vault never accepted is passed over, as such a checkpoint
        // is (`superseded_checkpoint`): it can never be posted, and nothing is signed over it.
        let mut superseded = false;
        if self.trusted_signer.is_some_and(|trusted| trusted != signer) {
            match self.authorities.get(&cp.seq) {
                // A superseded key's copy of the link the vault took from a later key at the same root.
                Some(authority) if self.replaced(authority, cp, signer) => superseded = true,
                Some(authority) => authority.verify(cp)?,
                None if self.superseded(signer) => superseded = true,
                None => bail!("interval link signer differs from trusted recovery authority"),
            }
        }
        let at_tip = last == Some(cp.seq);
        let held = if at_tip { Some(B256::from(self.command_prefix)) } else { self.prefix_ring.prefix_at(cp.seq) };
        if let Some(held) = held.filter(|_| self.holds_prefix()) {
            ensure!(v3.prefix == held, "interval link {} signs prefix {}, the replay's is {held}", cp.seq, v3.prefix);
        }
        // The check above runs only while the ring of recent prefixes holds the link's seq. A link from a discarded
        // history, logged once the seq has left the ring, would set the next link's points from its prefix. A rebuild
        // stores its own prefix at each link it takes, and a replay stores the prefix of each link it applies. So a
        // link whose prefix differs from the stored one fails the replay with an error, even when a known signer
        // signed it.
        if let Some(kept) = self.points.kept_at(cp.seq) {
            ensure!(v3.prefix == kept, "interval link {} signs prefix {}, the replay kept {kept}", cp.seq, v3.prefix);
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
        // The vault's checkpoint may be this link, which a recovery goes on from. The link then anchors the recovery,
        // as a checkpoint entry there would. It replaces the state the replay took at its seq with no entry
        // (`anchor_unheld`). That state has no signature, and the checkpoint worker checks the anchor's signature.
        if !superseded
            && self.recovery_origin.is_some_and(|origin| {
                origin.has_checkpoint && origin.seq == cp.seq && origin.root.to_string() == cp.root
            })
            && self.recovery_anchor.as_ref().is_none_or(|anchor| anchor.signature.is_empty())
        {
            if self.recovery_anchor.is_none() {
                self.recovery_anchor_ts = Some(self.engine.now());
            }
            (self.recovery_anchor, self.recovery_anchor_work) = (Some(cp.clone()), Some(work.clone()));
        }
        // A recovery takes the link as it takes a checkpoint entry over the anchor or an outstanding checkpoint.
        if let Some(origin) = self.recovery_origin.filter(|_| !superseded)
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
