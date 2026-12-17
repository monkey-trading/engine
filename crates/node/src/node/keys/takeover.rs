//! A takeover's first start under the new signer: the log cut back to the vault's finalized checkpoint.

use std::cmp::Ordering;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, bail};
use engine_core::command::Sequenced;
use engine_core::pre_open::Rollback;
use engine_core::types::AccountId;

use crate::checkpoints::Takeover;
use crate::config::NodeConfig;
use crate::log::{Checkpoint, LogEntry, Offset, SegmentedLog};
use crate::tee::EnclaveKey;

/// On a takeover's first start under the new signer, cuts the log to the vault's finalized
/// checkpoint. The standby's copy kept the outgoing operator's later published checkpoints past
/// the vault's latest; their signatures are unpostable now, and writable recovery admits only
/// what the vault accepted, so the unposted tail goes before recovery opens the log. The cut runs
/// behind a `takeover.json` marker (`standby::cut_marked`), and a cut a crash interrupted is finished at
/// the next start before anything reads the log. Returns the rollback a cut that dropped commands made, which
/// the start records before any other command (`Sequencer::resume_after_rollback`); a cut a crash interrupted
/// and the next start finished returns none, so that start resumes with no record and no pre-open window.
/// Error cases:
/// - a promotion's record names this key, the chain or log cannot be read, or the cut cannot complete
pub(in crate::node) async fn cut_to_finalized_anchor(
    cfg: &NodeConfig,
    key: &Arc<EnclaveKey>,
) -> anyhow::Result<Option<Rollback>> {
    use crate::checkpoints::{CheckpointChain, View};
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
    let Some(chain) = crate::handover::vault_reader(cfg)? else { return Ok(None) };
    let state = chain.state(View::Finalized).await?;
    if state.signer != AccountId(key.address()) {
        return Ok(None);
    }
    let Some(anchor) = state.checkpoint else { return Ok(None) };
    let Some(to) = cut_due(dir, state.signer, anchor)? else { return Ok(None) };
    let rollback = rollback_of(dir, &to)?;
    // Behind the marker every open of a copy finishes from, published and removed for good.
    crate::standby::cut_marked(dir, &to)?;
    Ok(rollback)
}

/// The rollback cutting the log in `dir` back to the checkpoint `to` names makes: that checkpoint, and the sequenced
/// time from its command's stamp to the stamp of the last command after it, which the cut drops; `None` when it
/// drops no command. Read from the checkpoint's command on, as `cut_due` reads the log.
/// Error cases:
/// - the log cannot be read from the checkpoint's command on, holds no command at its seq while it holds commands
///   after it, or the checkpoint's root is not a 32-byte hex root
fn rollback_of(dir: &Path, to: &Takeover) -> anyhow::Result<Option<Rollback>> {
    let (mut from_ms, mut to_ms) = (None, None);
    SegmentedLog::open_from(dir, Offset::start_of(to.seq), |entry| {
        if let LogEntry::Command(command) = entry {
            let Sequenced { seq, ts, .. } = command.sequenced;
            match seq.cmp(&to.seq) {
                Ordering::Equal => from_ms = Some(ts),
                Ordering::Greater => to_ms = Some(ts),
                Ordering::Less => {}
            }
        }
        Ok(())
    })?;
    let Some(to_ms) = to_ms else { return Ok(None) };
    let from_ms = from_ms.with_context(|| format!("the log holds commands after seq {} but none at it", to.seq))?;
    let checkpoint_root = to.root.parse().with_context(|| format!("the vault's checkpoint root {}", to.root))?;
    Ok(Some(Rollback { checkpoint_seq: to.seq, checkpoint_root, from_ms, to_ms }))
}

/// The cut back to the vault's finalized checkpoint `(seq, root)` that the log in `dir` is due under
/// `signer`, the vault's: one unless the log's last checkpoint is `signer`'s, or is the vault's
/// checkpoint itself. Only a tail another key signed is cut: a node's own unposted checkpoints are its
/// poster's queued work, which an ordinary restart keeps. An ordinary restart finds its own key's in
/// the log's newest segments, and so reads no more of a long log than of a short one. The signer it
/// finds there is not checked against the signature, but one forged to name this key cuts nothing,
/// and recovery's replay refuses a checkpoint this key did not sign. A cut writes the log, so it is
/// decided on a read of every segment it could cut, from the one holding the vault's checkpoint's command
/// on, which refuses one that does not open, or a checkpoint whose signer is not an address, before anything
/// is cut; the segments before it need not be on this host. A log that holds no checkpoint from there on is
/// judged by its last one, as the newest segments give it.
/// Error cases:
/// - the log cannot be read from the vault's checkpoint's command on, or a checkpoint's signer there is not an
///   address
fn cut_due(dir: &Path, signer: AccountId, (seq, root): (u64, String)) -> anyhow::Result<Option<Takeover>> {
    let signer_of = |checkpoint: &Checkpoint| checkpoint.signer.parse::<AccountId>();
    let newest = crate::log::last_checkpoint(dir)?;
    if newest.as_ref().map(signer_of).transpose()? == Some(signer) {
        return Ok(None);
    }
    let mut last: Option<Checkpoint> = None;
    SegmentedLog::open_from(dir, Offset::start_of(seq), |entry| {
        if let LogEntry::Checkpoint(checkpoint) = entry {
            signer_of(&checkpoint)?;
            last = Some(checkpoint);
        }
        Ok(())
    })?;
    let Some(last) = last.or(newest) else { return Ok(None) };
    if signer_of(&last)? == signer || (last.seq <= seq && last.root == root) {
        return Ok(None);
    }
    Ok(Some(Takeover { seq, root, signer }))
}

#[cfg(test)]
mod tests {
    use engine_core::command::{Command, Sequenced};

    use super::*;
    use crate::log::{CommandEntry, Manifest};
    use crate::test_support::{TestSequencer, dev_config, log_entries, scratch_dir};

    const OURS: AccountId = AccountId([0x11; 20]);
    const OUTGOING: AccountId = AccountId([0x22; 20]);
    const UNREADABLE: AccountId = AccountId([0x33; 20]);

    /// A takeover start finishes a cut its marker names before it reads the log, even when what the crash
    /// left opens, and removes the marker: none is left to cut the log again once it grows.
    #[tokio::test]
    async fn a_takeover_start_finishes_a_marked_cut_before_it_reads_the_log() {
        let dir = scratch_dir("takeover-start-marker");
        let node = TestSequencer::start(&dir, 1024);
        for _ in 0..6 {
            node.submit(Command::Tick).await;
        }
        node.stop().await;
        let first = log_entries(&dir)
            .into_iter()
            .find_map(|entry| match entry {
                LogEntry::Checkpoint(checkpoint) => Some(checkpoint),
                _ => None,
            })
            .expect("the log holds a checkpoint");
        let key = Arc::new(EnclaveKey::test_key());
        let marker =
            crate::checkpoints::Takeover { seq: first.seq, root: first.root.clone(), signer: AccountId(key.address()) };
        std::fs::write(dir.join("takeover.json"), serde_json::to_vec(&marker).unwrap()).unwrap();
        let mut cfg = dev_config();
        (cfg.node.log_dir, cfg.tee.sealing) = (dir.clone(), None);
        // Whatever the chain answers, the cut is finished first.
        let _ = cut_to_finalized_anchor(&cfg, &key).await;
        assert!(!dir.join("takeover.json").exists(), "the marker outlived its cut");
        assert!(
            matches!(log_entries(&dir).last(), Some(LogEntry::Checkpoint(checkpoint)) if checkpoint.seq == first.seq),
            "the cut was not finished"
        );
    }

    /// An ordinary restart, whose last checkpoint is its own key's, reads the log's newest segments
    /// alone: a segment before them that no longer reads, which a whole read refuses, cuts nothing.
    #[test]
    fn an_ordinary_restart_is_decided_from_the_newest_segments() {
        let dir = log("takeover-ours", &[(1, OUTGOING, 1), (3, OURS, 3)]);
        damage_first_segment(&dir);
        assert!(SegmentedLog::open(&dir, |_| Ok(())).is_err(), "a whole read refuses the first segment");
        assert_eq!(cut_due(&dir, OURS, (1, root(1))).unwrap(), None);
    }

    /// A tail another key signed past the vault's checkpoint is cut back to it, a log that holds the
    /// vault's checkpoint last is not, and a cut is decided on a read of every segment it could cut, which
    /// refuses a log a segment of which no longer reads before anything is cut.
    #[test]
    fn a_cut_is_due_only_for_another_keys_tail_and_decided_on_a_read_of_what_it_cuts() {
        let dir = log("takeover-due", &[(1, OUTGOING, 1), (3, OUTGOING, 3)]);
        let due = cut_due(&dir, OURS, (1, root(1))).unwrap();
        assert_eq!(due.map(|to| (to.seq, to.root, to.signer)), Some((1, root(1), OURS)));
        assert_eq!(cut_due(&dir, OURS, (3, root(3))).unwrap(), None, "the log ends at the vault's checkpoint");
        damage_first_segment(&dir);
        cut_due(&dir, OURS, (1, root(1))).expect_err("a log that does not open is refused, so nothing is cut");
    }

    /// A cut is refused when any checkpoint the read it is decided on finds names a signer that is not an
    /// address, not only the last.
    #[test]
    fn a_cut_is_refused_over_any_checkpoint_whose_signer_is_not_an_address() {
        let dir = log("takeover-signer", &[(1, OUTGOING, 1), (2, UNREADABLE, 2), (3, OUTGOING, 3)]);
        let newest = dir.join("00000000000000000002.jsonl");
        let text = std::fs::read_to_string(&newest).unwrap();
        assert!(!Manifest::load(&dir).unwrap().segments.iter().any(|listed| dir.join(&listed.file) == newest));
        std::fs::write(&newest, text.replace(&UNREADABLE.to_string(), "0xnot-an-address")).unwrap();
        cut_due(&dir, OURS, (1, root(1))).expect_err("an unreadable signer is refused, so nothing is cut");
    }

    /// A cut reads the log only from the segment holding the vault's checkpoint's command on: the segments
    /// before it may be gone from this host, as when only the archive holds them, and one there that no longer
    /// reads decides nothing.
    #[test]
    fn a_cut_reads_no_segment_before_the_vaults_checkpoint() {
        let dir = log("takeover-archived", &[(1, OUTGOING, 1), (3, OUTGOING, 3), (5, OUTGOING, 5)]);
        damage_first_segment(&dir);
        let due = cut_due(&dir, OURS, (3, root(3))).unwrap();
        assert_eq!(due.map(|to| (to.seq, to.root)), Some((3, root(3))));
        std::fs::remove_file(dir.join("00000000000000000000.jsonl")).unwrap();
        let due = cut_due(&dir, OURS, (3, root(3))).unwrap();
        assert_eq!(due.map(|to| (to.seq, to.root)), Some((3, root(3))), "the first segment is only in the archive");
    }

    // ── Helpers ──

    /// A log in a directory named for `label` of a command at each seq to the last checkpoint's, in
    /// segments of two commands, with a checkpoint `(seq, signer, root)` after the command at each seq.
    fn log(label: &str, checkpoints: &[(u64, AccountId, u8)]) -> std::path::PathBuf {
        let dir = scratch_dir(label);
        let manifest = tokio::sync::watch::channel(Manifest::default()).0;
        let mut writer = SegmentedLog::open(&dir, |_| Ok(())).unwrap().into_writer(2, manifest).unwrap();
        let last = checkpoints.last().map_or(0, |(seq, _, _)| *seq);
        for seq in 0..=last {
            let sequenced = Sequenced { seq, ts: i64::try_from(seq).unwrap(), cmd: Command::Tick };
            writer
                .append(&LogEntry::Command(CommandEntry { sequenced, events: Some(Vec::new()), seal: None }))
                .unwrap();
            for (_, signer, byte) in checkpoints.iter().filter(|(at, _, _)| *at == seq) {
                writer.append(&LogEntry::Checkpoint(checkpoint(seq, *signer, *byte))).unwrap();
            }
        }
        writer.flush().unwrap();
        dir
    }

    /// A checkpoint at `seq` that `signer` names, with `root(byte)`.
    fn checkpoint(seq: u64, signer: AccountId, byte: u8) -> Checkpoint {
        Checkpoint {
            parent: None,
            seq,
            root: root(byte),
            signature: format!("0x{}", "00".repeat(65)),
            signer: signer.to_string(),
            domain: None,
            pq_signature: None,
            deferred_withdrawals: false,
            v3: None,
        }
    }

    /// The root every byte of which is `byte`.
    fn root(byte: u8) -> String {
        format!("0x{}", hex::encode([byte; 32]))
    }

    /// Rewrites the log's first segment, which its listing then no longer matches.
    fn damage_first_segment(dir: &Path) {
        let first = dir.join("00000000000000000000.jsonl");
        let mut bytes = std::fs::read(&first).unwrap();
        bytes.extend_from_slice(b"\n");
        std::fs::write(first, bytes).unwrap();
    }
}
