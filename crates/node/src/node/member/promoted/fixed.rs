//! What a promotion holds the copy to of what it fixed: the outgoing epoch's latest head and the vault's latest
//! checkpoint. A promotion past a struck epoch also cuts the copy back, to the checkpoint it fixed. When the strike
//! left the vault no checkpoint, the copy goes back to its genesis end instead (`genesis`).

use std::path::Path;

use anyhow::Context;

use crate::checkpoints::Takeover;
use crate::config::NodeConfig;
use crate::sequencer::replay::LiveReplay;
use crate::standby_key::chain::Promotion;

/// What a promotion past a struck epoch does with its copy (`struck_decision`).
#[derive(Debug)]
pub(super) enum Struck {
    /// The copy goes on as it stands. No strike retired the outgoing signer, or the copy ends at the checkpoint that
    /// the promotion fixed.
    Keep,
    /// The copy is cut back to this point.
    Cut(Resume),
    /// The copy cannot go on, for the reason given, however often it is read again.
    Refused(anyhow::Error),
}

/// Where a promotion past a struck epoch cuts the copy back to (`struck_cut`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Resume {
    /// The checkpoint the promotion fixed, which the copy holds at its root.
    Checkpoint(Takeover),
    /// The copy's genesis end, the seal over its genesis credit at this seq, when the promotion fixed no checkpoint.
    Genesis(u64),
}

impl Resume {
    /// Returns the seq of the last command the copy keeps.
    pub(super) fn seq(&self) -> u64 {
        match self {
            Resume::Checkpoint(to) => to.seq,
            Resume::Genesis(seq) => *seq,
        }
    }
}

/// Decides what a promotion past a struck epoch does with the copy that `replica` holds in `cfg`'s log directory. It
/// reads the copy. When the decision is a cut to the genesis end of a carried genesis, the function also reads the
/// source vault. It cuts nothing, so a copy that it rejects stays as it is.
/// Error cases:
/// - the copy or the source vault cannot be read, which the start tries again
pub(super) async fn struck_decision(
    cfg: &NodeConfig,
    replica: &LiveReplay,
    promotion: &Promotion,
) -> anyhow::Result<Struck> {
    let Some(cut) = struck_resume(replica, promotion, cfg) else { return Ok(Struck::Keep) };
    let to = match cut {
        Ok(to) => to,
        Err(e) if crate::log::unreadable(&e) => return Err(e),
        Err(e) => return Ok(Struck::Refused(e)),
    };
    Ok(match carried_refusal(cfg, replica, &to).await? {
        Some(refused) => Struck::Refused(refused),
        None => Struck::Cut(to),
    })
}

/// Returns where the copy in `cfg`'s log directory is cut back to, when `promotion` follows a strike that retired the
/// outgoing signer and the copy runs past the checkpoint the promotion fixed (`struck_cut`). Returns `None` otherwise,
/// when the copy goes on as it stands.
pub(super) fn struck_resume(
    replica: &LiveReplay,
    promotion: &Promotion,
    cfg: &NodeConfig,
) -> Option<anyhow::Result<Resume>> {
    (promotion.struck && replica.last_seq() > Some(promotion.checkpoint_seq))
        .then(|| struck_cut(replica, promotion, cfg))
}

/// Cuts the copy in `dir`, which no reader holds open, back to `to`. It keeps beside the copy first the rollback that
/// the cut makes, so the promoted start records the rollback before any other command. The start drops the custody
/// cursors past the cut (`custody::cursor::forget_cut`). A cut to a checkpoint runs behind the takeover marker, and a
/// cut to the genesis end behind the sealed cut's marker (`standby::cut_to_seal`).
/// Error cases:
/// - the rollback cannot be kept or the cut cannot complete
pub(super) fn cut_back(dir: &Path, to: &Resume) -> anyhow::Result<()> {
    match to {
        Resume::Checkpoint(to) => {
            crate::standby::keep_rollback(dir, to)?;
            crate::standby::cut_marked(dir, to)
        }
        Resume::Genesis(seq) => {
            crate::standby::keep_seal_rollback(dir, *seq)?;
            crate::standby::cut_to_seal(dir, *seq)
        }
    }
}

/// Returns where a promotion past a struck epoch cuts the copy in `cfg`'s log directory back to. That is the checkpoint
/// the promotion fixed, the vault's latest that the strike left, which the copy holds at its root. When the strike left
/// the vault no checkpoint, the promotion fixed none, and the copy goes back to its genesis end
/// (`genesis::genesis_end`), as a node's start under `cfg` would have written it.
/// Error cases:
/// - the promotion fixed a checkpoint, and the copy holds another root or none at its seq
/// - the promotion fixed no checkpoint, and the copy holds no such genesis end, or cannot be read
pub(super) fn struck_cut(replica: &LiveReplay, promotion: &Promotion, cfg: &NodeConfig) -> anyhow::Result<Resume> {
    if promotion.checkpoint_seq == 0 {
        let operator = cfg.operator()?;
        let end = super::genesis::genesis_end(&cfg.node.log_dir, &cfg.genesis, operator);
        return end.map(Resume::Genesis).context(
            "the strike left the vault no checkpoint, and the copy holds no genesis end to go on from; the timelock \
             installs the next signer",
        );
    }
    let root = format!("{:#x}", promotion.checkpoint_root);
    let held = replica
        .checkpoint_at(promotion.checkpoint_seq)
        .filter(|checkpoint| checkpoint.root.eq_ignore_ascii_case(&root))
        .with_context(|| {
            format!("the copy lacks the checkpoint at seq {} with root {root}", promotion.checkpoint_seq)
        })?;
    let signer = held.signer.parse().context("the fixed checkpoint's signer")?;
    Ok(Resume::Checkpoint(Takeover { seq: promotion.checkpoint_seq, root: held.root.clone(), signer }))
}

/// Returns why the copy that `replica` holds cannot go on from `to`, or `None` when it can. Only a cut to the genesis
/// end of a genesis that carried another log's state is checked. No checkpoint of this vault covers such a genesis, and
/// the engine proves each carried part against the root that the carry names. The carried source must therefore be the
/// source vault's last accepted checkpoint (`carry::source_accepted`).
/// Error cases:
/// - the source vault cannot be read, which the start tries again
pub(super) async fn carried_refusal(
    cfg: &NodeConfig,
    replica: &LiveReplay,
    to: &Resume,
) -> anyhow::Result<Option<anyhow::Error>> {
    let (Resume::Genesis(_), Some(source)) = (to, replica.engine().carried_from()) else { return Ok(None) };
    if crate::carry::source_accepted(cfg, source).await.context("reading the carried genesis's source vault")? {
        return Ok(None);
    }
    Ok(Some(anyhow::anyhow!(
        "the copy's genesis carries from {source:?}, which is not the source vault's last accepted checkpoint"
    )))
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
