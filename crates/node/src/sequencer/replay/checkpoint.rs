//! A checkpoint entry's replay: its root and signature, its signer's authority, the outstanding work a recovery
//! resumes, and, for a v3 checkpoint, what it commits to of the log behind it, each against what the replay holds.

use anyhow::{bail, ensure};
use engine_core::eip712::B256;
use engine_core::types::AccountId;

use crate::checkpoints::Work;
use crate::log::{Assignment, Checkpoint};
use crate::sequencer::replay::{Replay, ensure_signed};

impl Replay {
    /// Applies the checkpoint `cp`, the log's next entry (see `Replay::apply_entry`).
    /// Error cases:
    /// - a checkpoint for a seq other than the last applied, or a root that differs from the replayed state
    /// - a signature, signer or outstanding parent that fails its check (`admit_outstanding`)
    /// - a v3 checkpoint whose commitments differ from the replay's (`check_v3`)
    pub(super) fn apply_checkpoint(&mut self, cp: &Checkpoint) -> anyhow::Result<()> {
        let engine = &mut self.engine;
        // The run of seals before the checkpoint is checked first: it is the earlier fault.
        self.origin.end_run()?;
        if cp.deferred_withdrawals {
            self.deferred
                .extend(self.approved.drain(..).map(|(account, amount, nonce)| (cp.seq, account, amount, nonce)));
        } else {
            ensure_signed(self.logs_events, &self.approved, engine.last_seq())?;
        }
        if engine.last_seq() != Some(cp.seq) {
            bail!("checkpoint for seq {} found after seq {:?}", cp.seq, engine.last_seq());
        }
        self.roots.checkpoint(engine, cp.seq, &cp.root)?;
        let checkpoint_domain = crate::checkpoints::signature::verify_with_domain(cp, engine, self.domain)?;
        self.requires_checkpoint_gate |= cp.parent.is_some();
        self.payout_checkpoints.insert(cp.seq, cp.root.parse()?);
        let signer = cp.signer.parse()?;
        self.signers_seen.insert(signer);
        if let Some(attested) = &self.attested {
            ensure!(
                attested.contains(&signer),
                "checkpoint signer {signer} at seq {} has no verified attestation",
                cp.seq
            );
        }
        self.check_v3(cp, signer)?;
        // Every checkpoint entry is a prefix point, one a superseded key signed included (`log::points`).
        if self.holds_prefix() {
            self.points.checkpoint(cp.seq, self.command_prefix.into());
        }
        if self.trusted_signer.is_some_and(|trusted| trusted != signer)
            && self.superseded_checkpoint(cp, signer, checkpoint_domain)?
        {
            return Ok(());
        }
        self.checkpoint_signers.insert(signer);
        if self
            .recovery_origin
            .is_some_and(|parent| parent.has_checkpoint && parent.seq == cp.seq && parent.root.to_string() == cp.root)
        {
            self.recovery_anchor = Some(cp.clone());
            self.recovery_anchor_ts = Some(self.engine.now());
            self.recovery_anchor_work = Some(Work::capture(cp.clone(), self.accounting, &self.engine));
        }
        self.checkpoints += 1;
        // Every checkpoint after the anchor on an outstanding chain, the main one or the fallback chain beside it: a
        // recovery sorts them (`recovery::chains`).
        if let Some(parent) = self.recovery_parent
            && let Some(signed) = cp.parent
            && (!parent.has_checkpoint || cp.seq > parent.seq)
        {
            let mut taken = true;
            if signed != parent {
                // An outstanding checkpoint a gap's edge proved, which the log lacks, may be the parent a replacement
                // names; a checkpoint entry the log holds on no outstanding chain is a dead chain's.
                let held = self.payout_checkpoints.get(&signed.seq) == Some(&signed.root)
                    && self.proved_checkpoint(signed.seq).is_none();
                let origin = (self.recovery_origin, self.outstanding_proved(signed), held);
                taken = admit_outstanding(&self.recovery_work, origin, signed, signer)?;
                if taken {
                    self.supersede_proved_after(signed, cp.seq);
                }
            }
            if taken {
                self.recovery_work.push(Work::capture(cp.clone(), self.accounting, &self.engine));
                self.recovery_parent =
                    Some(crate::log::CheckpointParent { has_checkpoint: true, seq: cp.seq, root: cp.root.parse()? });
            }
        }
        self.origin.checkpoint(cp, checkpoint_domain, self.trusted_signer.is_some() || self.attested.is_some())?;
        self.last_signed_checkpoint = Some(cp.clone());
        self.last_checkpoint_offset = self.last_offset;
        self.genesis.checkpoint();
        // The checkpoint covers the last command applied, whose stamp is the engine's time.
        self.last_checkpoint_ts = Some(self.engine.now());
        Ok(())
    }

    /// Checks what a v3 checkpoint `cp`, signed by `signer`, commits to against the replay at its seq: the
    /// cumulative command prefix and the points root of its interval, which a range from a snapshot that carries no
    /// replay state does not hold, and so refuses the checkpoint (`holds_prefix`), the stamp of its command, the
    /// engine's inputs digest, the seal link after its command, the signer epoch the command's seal signs when
    /// `signer` sealed it in the v2 format, no lower than an earlier v3 checkpoint's, and the assignment the engine
    /// names. Nothing for a v1 or v2 checkpoint.
    /// Error cases:
    /// - any of those differs, naming the field and both values
    fn check_v3(&mut self, cp: &Checkpoint, signer: AccountId) -> anyhow::Result<()> {
        let (Some(v3), Some(parent)) = (&cp.v3, cp.parent) else { return Ok(()) };
        let seq = cp.seq;
        ensure!(
            self.holds_prefix(),
            "checkpoint {seq} is v3, whose prefix a range from a snapshot carrying no replay state cannot check: \
             replay the log whole, or in ranges from snapshots that carry it"
        );
        let prefix = B256::from(self.command_prefix);
        ensure!(v3.prefix == prefix, "checkpoint {seq} signs prefix {}, the replay's is {prefix}", v3.prefix);
        let points = self.points.root(parent, seq, prefix, |at| self.prefix_ring.prefix_at(at))?;
        ensure!(v3.points == points, "checkpoint {seq} signs points root {}, the replay's is {points}", v3.points);
        let stamp = u64::try_from(self.engine.now()).unwrap_or_default();
        ensure!(v3.stamp == stamp, "checkpoint {seq} signs stamp {}, its command's is {stamp}", v3.stamp);
        let inputs = self.engine.inputs_digest();
        ensure!(v3.inputs == inputs, "checkpoint {seq} signs inputs digest {}, the replay's is {inputs}", v3.inputs);
        let link = self.tip_link;
        ensure!(v3.seal_link == link, "checkpoint {seq} signs seal link {}, the replay's is {link}", v3.seal_link);
        if let Some((sealer, Some(epoch))) = self.tip_seal
            && sealer == signer
        {
            ensure!(v3.epoch == epoch, "checkpoint {seq} signs epoch {}, its command's seal epoch {epoch}", v3.epoch);
        }
        if let Some(earlier) = self.last_v3_epoch {
            ensure!(v3.epoch >= earlier, "checkpoint {seq} signs epoch {} after one of epoch {earlier}", v3.epoch);
        }
        self.last_v3_epoch = Some(v3.epoch);
        let signed = Some((v3.assignment.release, v3.assignment.generation));
        let named = Assignment::of(&self.engine, signed, signed);
        if !v3.assignment.named_by(&self.engine) {
            bail!("checkpoint {seq} signs assignment {:?}, the log names {named:?}", v3.assignment);
        }
        Ok(())
    }
}

/// Whether to take an outstanding checkpoint `signer` signed over `signed`, which is not the last outstanding one. Over
/// the anchor `origin`, an earlier outstanding one in `work`, or an outstanding one a gap's edge proved when `proved`, it
/// is taken: a replacement the node signed over a checkpoint the vault refused for good, or a link of the fallback chain
/// beside the main one (`checkpoints::chains`), which only a recovery that knows the store's cap tells apart
/// (`recovery::chains`). Either way every outstanding one after its parent must be `signer`'s: only the key that signed
/// them supersedes them, and another key's chain beside them breaks. Over a checkpoint entry the log holds that no
/// outstanding chain reaches, `held`, it is a dead chain's, which the vault can no longer take, and is not taken.
/// Error cases:
/// - `signed` is none of these, or another key signed an outstanding one after it
pub(super) fn admit_outstanding(
    work: &[Work],
    (origin, proved, held): (Option<crate::log::CheckpointParent>, bool, bool),
    signed: crate::log::CheckpointParent,
    signer: AccountId,
) -> anyhow::Result<bool> {
    let root = signed.root.to_string();
    let outstanding = origin == Some(signed)
        || proved
        || work.iter().any(|work| (work.checkpoint.seq, &work.checkpoint.root) == (signed.seq, &root));
    if !outstanding {
        ensure!(held, "outstanding checkpoint has a divergent signed parent");
        return Ok(false);
    }
    let after = work.iter().filter(|work| work.checkpoint.seq > signed.seq);
    let own = after.into_iter().all(|work| work.checkpoint.signer.parse::<AccountId>().ok() == Some(signer));
    ensure!(own, "outstanding checkpoint has a divergent signed parent");
    Ok(true)
}

impl Replay {
    /// Whether the replay holds the cumulative command prefix: a whole replay, one from a snapshot that carries its
    /// replay state, and a ranged audit's range from the log's start do; a range from a snapshot that carries none
    /// does not.
    pub(super) fn holds_prefix(&self) -> bool {
        self.range.as_ref().is_none_or(|range| range.start.is_none())
    }
}
