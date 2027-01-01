//! A takeover's first start under the new signer: the log cut back to the vault's finalized checkpoint.

use std::path::Path;
use std::sync::Arc;

use anyhow::bail;
use engine_core::pre_open::Rollback;
use engine_core::types::AccountId;
use tracing::error;

use crate::checkpoints::Takeover;
use crate::config::NodeConfig;
use crate::log::{Checkpoint, LogEntry, Offset, SegmentedLog};
use crate::tee::EnclaveKey;

/// On a takeover's first start under the new signer, cuts the log to the vault's finalized
/// checkpoint. The standby's copy kept the outgoing operator's later published checkpoints past
/// the vault's latest; their signatures are unpostable now, and writable recovery admits only
/// what the vault accepted, so the unposted tail goes before recovery opens the log. The cut runs
/// behind a `takeover.json` marker (`standby::cut_marked`), and a cut a crash interrupted is finished at
/// the next start before anything reads the log. A cut that drops commands is a rollback, kept beside the log before
/// the cut runs (`standby::keep_rollback`, over one the standby's own cut kept), and the start records it before any
/// other command (`Sequencer::resume_kept_rollback`). Returns the rollback kept, whether this start's cut or an
/// earlier one made it, for the start to check against the log it recovers.
/// Error cases:
/// - a promotion's record names this key, the chain or log cannot be read, the cut cannot complete, or the rollback
///   record beside the log cannot be read (Critical `rollback_record_unreadable`)
/// - a strike retired a signer and left the vault no checkpoint, while the log's tip is another key's (Critical
///   `takeover_without_checkpoint`)
///
/// After such a strike, a start on an empty log drops the custody cursors the set-aside log left beside it
/// (`fresh_after_strike`), so the watcher credits every deposit and staking event again from the vault.
pub(in crate::node) async fn cut_to_finalized_anchor(
    cfg: &NodeConfig,
    key: &Arc<EnclaveKey>,
) -> anyhow::Result<Option<Rollback>> {
    // A promoted member's copy keeps every command the promotion fixed: it resumes from the copy
    // (`member::promoted`), and no start cuts it back to the anchor.
    if let Some(sealing) = &cfg.tee.sealing
        && crate::node::member::promoted::Record::load(&sealing.dir)?
            .is_some_and(|record| record.key == AccountId(key.address()))
    {
        bail!(
            "a promotion made this key the vault's signer from this copy (promotion.json): it resumes from the \
             copy as a member, never cut back to the vault's anchor"
        );
    }
    let dir = cfg.node.log_dir.as_path();
    // A cut a crash interrupted is finished before anything reads the log, whether or not what it left
    // opens: the marker every open of a copy acts on never outlives its cut to cut a grown log again.
    crate::standby::finish_cut(dir)?;
    let Some(chain) = crate::handover::vault_reader(cfg)? else { return crate::standby::kept_rollback(dir) };
    let kept = cut_against(dir, AccountId(key.address()), &chain).await?;
    fresh_after_strike(dir, crate::custody::cursor::paths(&cfg.custody), &chain).await?;
    Ok(kept)
}

/// Drops the custody cursors at `cursors` when the log in `dir` is empty, the vault holds no checkpoint and a strike
/// retired a signer (`Vault.struckEpoch`): the operator set the struck log aside, so the cursors name its commands, and
/// the fresh log credits every deposit and staking event again from the vault.
/// Error cases:
/// - the log's directory or the chain cannot be read, or a cursor cannot be read or removed
async fn fresh_after_strike<'a>(
    dir: &Path,
    cursors: impl IntoIterator<Item = &'a Path>,
    chain: &impl crate::checkpoints::CheckpointChain,
) -> anyhow::Result<()> {
    use crate::checkpoints::View;
    if last_command(dir)?.is_some() || chain.state(View::Finalized).await?.checkpoint.is_some() {
        return Ok(());
    }
    if struck(chain).await?.is_some() {
        crate::custody::cursor::forget_past(cursors, None)?;
    }
    Ok(())
}

/// What the vault records of a strike that retired a signer (`CheckpointChain::retired`), none on a vault deployed
/// before strikes, which reverts the read.
/// Error cases:
/// - the read fails for another reason than such a revert
async fn struck(
    chain: &impl crate::checkpoints::CheckpointChain,
) -> anyhow::Result<Option<crate::checkpoints::strikes::Retired>> {
    match chain.retired().await {
        Err(e) if format!("{e:#}").contains("revert") => Ok(None),
        read => read,
    }
}

/// `cut_to_finalized_anchor` over the vault `chain` reads, for the log in `dir` that `ours` signs.
/// Error cases:
/// - as `cut_to_finalized_anchor`
pub(crate) async fn cut_against(
    dir: &Path,
    ours: AccountId,
    chain: &impl crate::checkpoints::CheckpointChain,
) -> anyhow::Result<Option<Rollback>> {
    use crate::checkpoints::View;
    let state = chain.state(View::Finalized).await?;
    if state.signer != ours {
        return crate::standby::kept_rollback(dir);
    }
    let Some(anchor) = state.checkpoint else {
        refuse_without_anchor(dir, ours, chain).await?;
        return crate::standby::kept_rollback(dir);
    };
    let Some(to) = cut_due(dir, state.signer, anchor)? else { return crate::standby::kept_rollback(dir) };
    crate::standby::keep_rollback(dir, &to)?;
    // Behind the marker every open of a copy finishes from, published and removed for good.
    crate::standby::cut_marked(dir, &to)?;
    crate::standby::kept_rollback(dir)
}

/// Refuses the log in `dir` when its tip is another key's than `ours`, a strike retired a signer (`Vault.struckEpoch`)
/// and the vault holds no checkpoint, as after a strike of the first epoch inside its first challenge window: no
/// checkpoint is left to cut the struck epoch's commands back to, and none of them was paid against. The operator sets
/// the log aside and starts a fresh one. A log whose tip this key signed, as a restart of that fresh log finds before
/// its first checkpoint is final, is kept.
/// Error cases:
/// - the chain or the log's directory cannot be read, or the log is refused (Critical `takeover_without_checkpoint`)
async fn refuse_without_anchor(
    dir: &Path,
    ours: AccountId,
    chain: &impl crate::checkpoints::CheckpointChain,
) -> anyhow::Result<()> {
    let Some(sealer) = last_command(dir)? else { return Ok(()) };
    let tip = match sealer {
        Some(sealer) => Some(sealer),
        None => crate::log::last_checkpoint(dir)?.map(|checkpoint| checkpoint.signer.parse()).transpose()?,
    };
    if tip == Some(ours) {
        return Ok(());
    }
    let Some(struck) = struck(chain).await? else { return Ok(()) };
    error!(
        alert = "takeover_without_checkpoint",
        epoch = struck.epoch,
        "a strike retired signer epoch {}'s key and left the vault no checkpoint, so the log in {} holds commands no \
         checkpoint is left to cut back to: set the log aside and start this trading server on an empty log directory \
         under a release with new genesis times, which credits every deposit from the vault again",
        struck.epoch,
        dir.display()
    );
    bail!("the vault holds no checkpoint after a strike of epoch {}, and the log holds commands", struck.epoch)
}

/// The seal's signer of the last command the log in `dir` holds, none for a command with no seal, read from the newest
/// segment back until one holds a command; `None` when none does, as for an empty log or one whose writer a crash
/// stopped after it published a segment and before it wrote a command there. The signer is not checked against the
/// signature, but one forged to name this key keeps a log that recovery's replay then refuses.
/// Error cases:
/// - the log cannot be read
fn last_command(dir: &Path) -> anyhow::Result<Option<Option<AccountId>>> {
    for (first, _) in crate::log::list_segments(dir)?.into_iter().rev() {
        let mut last = None;
        SegmentedLog::open_from(dir, Offset::start_of(first), |entry| {
            if let LogEntry::Command(command) = entry {
                last = Some(command.seal.as_ref().map(|seal| seal.signer));
            }
            Ok(())
        })?;
        if last.is_some() {
            return Ok(last);
        }
    }
    Ok(None)
}

/// The cut back to the vault's finalized checkpoint `(seq, root)` that the log in `dir` is due under `signer`, the
/// vault's. No cut is due when the log's last checkpoint is `signer`'s. Nor is one due when that checkpoint is the
/// vault's own and no command after it carries another key's seal. Only a tail another key signed is cut: a node's own
/// unposted checkpoints are its poster's queued work, which an ordinary restart keeps. An ordinary restart finds its
/// own key's in the log's newest segments, and so reads no more of a long log than of a short one. The signer it finds
/// there is not checked against the signature, but one forged to name this key cuts nothing, and recovery's replay
/// refuses a checkpoint this key did not sign. A cut writes the log, so it is decided on a read of every segment it
/// could cut, from the one holding the vault's checkpoint's command on, which refuses one that does not open, or a
/// checkpoint whose signer is not an address, before anything is cut; the segments before it need not be on this host.
/// A log that holds no checkpoint from there on is judged by its last one, as the newest segments give it. A cut to a link
/// leaves it after the command at its own seq, with no command or checkpoint entry between them (`standby::cut_marked`).
/// Such a link counts as a checkpoint there. A link the gate logged after later commands counts for nothing here. Another key's commands after the vault's checkpoint are cut with a rollback kept, as after a new key
/// that never posted a checkpoint fails and a third takes over.
/// Error cases:
/// - the log cannot be read from the vault's checkpoint's command on, or a checkpoint's signer there is not an
///   address
fn cut_due(dir: &Path, signer: AccountId, (seq, root): (u64, String)) -> anyhow::Result<Option<Takeover>> {
    let signer_of = |checkpoint: &Checkpoint| checkpoint.signer.parse::<AccountId>();
    let newest = crate::log::last_checkpoint(dir)?;
    if newest.as_ref().map(signer_of).transpose()? == Some(signer) {
        return Ok(None);
    }
    // The last checkpoint from the vault's on, the last command no checkpoint follows, and whether a command after the
    // vault's checkpoint carries another key's seal.
    let (mut last, mut tip, mut foreign): (Option<Checkpoint>, Option<u64>, bool) = (None, None, false);
    SegmentedLog::open_from(dir, Offset::start_of(seq), |entry| {
        match entry {
            LogEntry::Command(command) => {
                let sealer = command.seal.as_ref().map(|seal| seal.signer);
                foreign |= command.sequenced.seq > seq && sealer.is_some_and(|sealer| sealer != signer);
                tip = Some(command.sequenced.seq);
            }
            LogEntry::Checkpoint(checkpoint) => {
                signer_of(&checkpoint)?;
                (last, tip) = (Some(checkpoint), None);
            }
            LogEntry::Link(link) if tip == Some(link.work.checkpoint.seq) => {
                signer_of(&link.work.checkpoint)?;
                last = Some(link.work.checkpoint);
            }
            LogEntry::Link(_) | LogEntry::Mac(_) | LogEntry::Withdrawal(_) | LogEntry::Pq(_) | LogEntry::Signer(_) => {}
        }
        Ok(())
    })?;
    // With no checkpoint at all, another key's commands after the vault's checkpoint still call for the cut.
    let Some(last) = last.or(newest) else { return Ok(foreign.then(|| Takeover { seq, root, signer })) };
    if signer_of(&last)? == signer || (last.seq <= seq && last.root == root && !foreign) {
        return Ok(None);
    }
    Ok(Some(Takeover { seq, root, signer }))
}

#[cfg(test)]
mod tests;
