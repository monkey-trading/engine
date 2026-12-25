//! What a promotion holds the copy to of what it fixed: the outgoing epoch's latest head and the vault's latest
//! checkpoint, and, past a struck epoch, the checkpoint its copy is cut back to.

use anyhow::Context;

use crate::sequencer::replay::LiveReplay;
use crate::standby_key::chain::Promotion;

/// The checkpoint the copy is cut back to when `promotion` follows a strike that retired the outgoing signer and the
/// copy runs past the checkpoint it fixed (`struck_cut`); none otherwise, when the copy goes on as it stands.
pub(super) fn struck_resume(
    replica: &LiveReplay,
    promotion: &Promotion,
) -> Option<anyhow::Result<crate::checkpoints::Takeover>> {
    (promotion.struck && replica.last_seq() > Some(promotion.checkpoint_seq)).then(|| struck_cut(replica, promotion))
}

/// Cuts the copy in `dir`, which no reader holds open, back to `to`, keeping the rollback that drops beside it first,
/// so the promoted start records it before any other command, and the start drops the custody cursors past it
/// (`custody::cursor::forget_past`).
/// Error cases:
/// - the rollback cannot be kept or the cut cannot complete
pub(super) fn cut_back(dir: &std::path::Path, to: &crate::checkpoints::Takeover) -> anyhow::Result<()> {
    crate::standby::keep_rollback(dir, to)?;
    crate::standby::cut_marked(dir, to)
}

/// The checkpoint a promotion past a struck epoch cuts the copy back to: the one the promotion fixed, which the copy
/// holds at its root.
/// Error cases:
/// - the promotion fixed no checkpoint, as after a strike that left the vault none, or the copy holds another root or
///   none at its seq
pub(super) fn struck_cut(replica: &LiveReplay, promotion: &Promotion) -> anyhow::Result<crate::checkpoints::Takeover> {
    anyhow::ensure!(
        promotion.checkpoint_seq > 0,
        "the strike left the vault no checkpoint, which no copy goes on from; the timelock installs the next signer"
    );
    let root = format!("{:#x}", promotion.checkpoint_root);
    let held = replica
        .checkpoint_at(promotion.checkpoint_seq)
        .filter(|checkpoint| checkpoint.root.eq_ignore_ascii_case(&root))
        .with_context(|| {
            format!("the copy lacks the checkpoint at seq {} with root {root}", promotion.checkpoint_seq)
        })?;
    let signer = held.signer.parse().context("the fixed checkpoint's signer")?;
    Ok(crate::checkpoints::Takeover { seq: promotion.checkpoint_seq, root: held.root.clone(), signer })
}

/// What the replica lacks of `promotion`'s prefixes, if anything: the outgoing epoch's latest head,
/// matched by link, and the vault's latest accepted checkpoint, matched by root.
pub(crate) fn missing(replica: &LiveReplay, promotion: &Promotion) -> Option<String> {
    let last = replica.last_seq().unwrap_or(0);
    if promotion.head_seq > 0 {
        match replica.link_at(promotion.head_seq) {
            Some(link) if link.link == promotion.head_link => {}
            Some(link) => {
                return Some(format!(
                    "the head at seq {} (it holds link {} there, not {})",
                    promotion.head_seq, link.link, promotion.head_link
                ));
            }
            None if last < promotion.head_seq => {
                return Some(format!("seqs {}..={} up to the outgoing epoch's head", last + 1, promotion.head_seq));
            }
            None => return Some(format!("the link at the outgoing epoch's head, seq {}", promotion.head_seq)),
        }
    }
    if promotion.checkpoint_seq > 0 {
        let root = format!("{:#x}", promotion.checkpoint_root);
        match replica.checkpoint_at(promotion.checkpoint_seq) {
            Some(checkpoint) if checkpoint.root.eq_ignore_ascii_case(&root) => {}
            Some(checkpoint) => {
                return Some(format!(
                    "the checkpoint at seq {} (it holds root {}, not {root})",
                    promotion.checkpoint_seq, checkpoint.root
                ));
            }
            None if last < promotion.checkpoint_seq => {
                return Some(format!(
                    "seqs {}..={} up to the vault's latest checkpoint",
                    last + 1,
                    promotion.checkpoint_seq
                ));
            }
            None => return Some(format!("the vault's latest checkpoint at seq {}", promotion.checkpoint_seq)),
        }
    }
    None
}
