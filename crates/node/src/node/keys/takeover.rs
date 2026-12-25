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
    if !crate::log::list_segments(dir)?.is_empty() || chain.state(View::Finalized).await?.checkpoint.is_some() {
        return Ok(());
    }
    if chain.retired().await?.is_some() {
        crate::custody::cursor::forget_past(cursors, None)?;
    }
    Ok(())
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
    if crate::log::list_segments(dir)?.is_empty() || tip_signer(dir)? == Some(ours) {
        return Ok(());
    }
    let Some(struck) = chain.retired().await? else { return Ok(()) };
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

/// The key that signed the tip of the log in `dir`: its last checkpoint's, as the newest segments give it, or with none,
/// the seal of its newest segment's last command; none for a log with neither. The signer is not checked against the
/// signature, but one forged to name this key keeps a log that recovery's replay then refuses.
/// Error cases:
/// - the log cannot be read, or a checkpoint's signer is not an address
fn tip_signer(dir: &Path) -> anyhow::Result<Option<AccountId>> {
    if let Some(checkpoint) = crate::log::last_checkpoint(dir)? {
        return Ok(Some(checkpoint.signer.parse()?));
    }
    let Some((newest, _)) = crate::log::list_segments(dir)?.pop() else { return Ok(None) };
    let mut sealer = None;
    SegmentedLog::open_from(dir, Offset::start_of(newest), |entry| {
        if let LogEntry::Command(command) = entry {
            sealer = command.seal.as_ref().map(|seal| seal.signer);
        }
        Ok(())
    })?;
    Ok(sealer)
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

    /// The rollback an earlier cut kept beside the log is what a start's cut returns when it cuts nothing itself, so
    /// the start records it.
    #[tokio::test]
    async fn a_start_that_cuts_nothing_returns_the_rollback_an_earlier_cut_kept() {
        let dir = log("takeover-kept", &[(1, OUTGOING, 1)]);
        let checkpoint_root = engine_core::eip712::B256::repeat_byte(1);
        let kept = engine_core::pre_open::Rollback { checkpoint_seq: 1, checkpoint_root, from_ms: 1, to_ms: 9 };
        crate::standby::mark_rollback(&dir, kept.clone()).unwrap();
        let mut cfg = dev_config();
        (cfg.node.log_dir, cfg.tee.sealing) = (dir.clone(), None);
        let key = Arc::new(EnclaveKey::test_key());
        assert_eq!(cut_to_finalized_anchor(&cfg, &key).await.unwrap(), Some(kept));
    }

    /// A vault that names `signer` and the checkpoint `anchor` as its finalized one.
    struct Vault {
        signer: AccountId,
        anchor: (u64, String),
    }

    impl crate::checkpoints::CheckpointChain for Vault {
        async fn state(&self, _view: crate::checkpoints::View) -> anyhow::Result<crate::checkpoints::VaultState> {
            let zero = engine_core::Fixed::ZERO;
            Ok(crate::checkpoints::VaultState {
                height: 1,
                signer: self.signer,
                checkpoint: Some(self.anchor.clone()),
                balance: zero,
                deposits: 0,
                deposited: zero,
                distributions_paid: zero,
            })
        }

        async fn post(&self, _checkpoint: &Checkpoint) -> anyhow::Result<()> {
            anyhow::bail!("this vault takes no checkpoints")
        }
    }

    /// A takeover start whose vault names this key and an earlier checkpoint keeps the rollback beside the log before
    /// it cuts, and returns it: the record names the checkpoint and the span the cut drops, and the log ends there.
    #[tokio::test]
    async fn a_cut_to_the_vaults_checkpoint_keeps_its_rollback_before_the_cut_and_returns_it() {
        let dir = log("takeover-wired", &[(1, OUTGOING, 1), (3, OUTGOING, 3)]);
        let vault = Vault { signer: OURS, anchor: (1, root(1)) };
        let returned = cut_against(&dir, OURS, &vault).await.unwrap();
        let expected = Rollback {
            checkpoint_seq: 1,
            checkpoint_root: engine_core::eip712::B256::repeat_byte(1),
            from_ms: 1,
            to_ms: 3,
        };
        assert_eq!(returned, Some(expected.clone()));
        assert_eq!(crate::standby::pending_rollback(&dir).unwrap(), Some(expected), "kept beside the log");
        assert!(!dir.join("takeover.json").exists(), "the cut ran to its end");
        assert!(
            matches!(log_entries(&dir).last(), Some(LogEntry::Checkpoint(checkpoint)) if checkpoint.seq == 1),
            "the log ends at the vault's checkpoint"
        );
        // A vault that names another signer cuts nothing and returns what was kept.
        let other = Vault { signer: OUTGOING, anchor: (1, root(1)) };
        assert_eq!(cut_against(&dir, OURS, &other).await.unwrap(), returned);
    }

    /// A rollback record that cannot be read or does not parse stops the start under Critical
    /// `rollback_record_unreadable` rather than resuming with no window, whether the start cuts nothing or is about
    /// to keep a new rollback over it.
    #[tokio::test]
    async fn an_unreadable_rollback_record_stops_the_start_under_a_critical_alert() {
        let (_guard, mut alerts) = crate::test_support::capture_alerts();
        let dir = log("takeover-unreadable", &[(1, OURS, 1)]);
        std::fs::write(dir.join("rollback.json"), b"not json").unwrap();
        let vault = Vault { signer: OUTGOING, anchor: (1, root(1)) };
        let error = cut_against(&dir, OURS, &vault).await.unwrap_err();
        assert!(format!("{error:#}").contains("parsing the rollback record"), "{error:#}");
        assert_eq!(alerts.try_recv().expect("an alert")["alert"], "rollback_record_unreadable");

        let dir = log("takeover-unreadable-cut", &[(1, OUTGOING, 1), (3, OUTGOING, 3)]);
        std::fs::write(dir.join("rollback.json"), b"not json").unwrap();
        let vault = Vault { signer: OURS, anchor: (1, root(1)) };
        cut_against(&dir, OURS, &vault).await.unwrap_err();
        assert_eq!(alerts.try_recv().expect("an alert")["alert"], "rollback_record_unreadable");
        assert!(dir.join("rollback.json").exists(), "the damaged record is left for the operator");
    }

    /// A vault that names `signer` and holds no checkpoint, after a strike that retired signer epoch `struck`'s key if
    /// it names one.
    struct Bare {
        signer: AccountId,
        struck: Option<u64>,
    }

    impl crate::checkpoints::CheckpointChain for Bare {
        async fn state(&self, _view: crate::checkpoints::View) -> anyhow::Result<crate::checkpoints::VaultState> {
            let zero = engine_core::Fixed::ZERO;
            Ok(crate::checkpoints::VaultState {
                height: 1,
                signer: self.signer,
                checkpoint: None,
                balance: zero,
                deposits: 0,
                deposited: zero,
                distributions_paid: zero,
            })
        }

        async fn post(&self, _checkpoint: &Checkpoint) -> anyhow::Result<()> {
            anyhow::bail!("this vault takes no checkpoints")
        }

        async fn retired(&self) -> anyhow::Result<Option<crate::checkpoints::strikes::Retired>> {
            Ok(self.struck.map(|epoch| crate::checkpoints::strikes::Retired { epoch, signer: OUTGOING, current: OURS }))
        }
    }

    /// A strike that retired a signer and left the vault no checkpoint refuses a log whose tip another key signed under
    /// Critical `takeover_without_checkpoint`, cutting nothing; a vault with no checkpoint and no strike, as before its
    /// first, keeps the log, an empty log starts, and so does a restart of a log this key signed the tip of.
    #[tokio::test]
    async fn a_strike_that_left_no_checkpoint_refuses_a_log_with_commands() {
        let (_guard, mut alerts) = crate::test_support::capture_alerts();
        let dir = log("takeover-no-anchor", &[(1, OUTGOING, 1), (3, OUTGOING, 3)]);
        let before = log_entries(&dir).len();
        let struck = Bare { signer: OURS, struck: Some(1) };
        let error = cut_against(&dir, OURS, &struck).await.unwrap_err();
        assert!(format!("{error:#}").contains("holds no checkpoint after a strike of epoch 1"), "{error:#}");
        let alert = alerts.try_recv().expect("an alert");
        assert_eq!((alert["alert"].as_str(), alert["epoch"].as_str()), ("takeover_without_checkpoint", "1"));
        assert_eq!(log_entries(&dir).len(), before, "nothing is cut");
        assert_eq!(cut_against(&dir, OURS, &Bare { signer: OURS, struck: None }).await.unwrap(), None);
        let empty = scratch_dir("takeover-no-anchor-empty");
        assert_eq!(cut_against(&empty, OURS, &struck).await.unwrap(), None, "a fresh log starts");
        let restarted = log("takeover-no-anchor-ours", &[(1, OURS, 1)]);
        assert_eq!(cut_against(&restarted, OURS, &struck).await.unwrap(), None, "a restart of this key's fresh log");
        assert!(alerts.try_recv().is_err(), "none of them pages");
    }

    /// After a strike that left the vault no checkpoint, a start on an empty log drops the custody cursors the set-aside
    /// log left, which name its commands; a start on a log that holds commands, or with no strike, keeps them.
    #[tokio::test]
    async fn a_fresh_log_after_such_a_strike_drops_the_set_aside_logs_cursors() {
        let host = scratch_dir("takeover-fresh-cursors");
        std::fs::create_dir_all(&host).unwrap();
        let (cursor, empty) = (host.join("custody.json"), host.join("log"));
        let write = || std::fs::write(&cursor, br#"{"log_seq": 12}"#).unwrap();
        write();
        fresh_after_strike(&empty, [cursor.as_path()], &Bare { signer: OURS, struck: None }).await.unwrap();
        assert!(cursor.exists(), "no strike, no drop");
        let struck = Bare { signer: OURS, struck: Some(1) };
        let held = log("takeover-fresh-held", &[(1, OURS, 1)]);
        fresh_after_strike(&held, [cursor.as_path()], &struck).await.unwrap();
        assert!(cursor.exists(), "a log that holds commands keeps its cursors");
        fresh_after_strike(&empty, [cursor.as_path()], &struck).await.unwrap();
        assert!(!cursor.exists(), "the set-aside log's cursor goes");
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

    /// The rollback a cut back to the vault's checkpoint makes names that checkpoint and the stamps from its command
    /// to the last command the cut drops; a cut that drops no command makes none.
    #[test]
    fn a_cut_names_the_checkpoint_and_the_time_it_drops() {
        let dir = log("takeover-rollback", &[(1, OUTGOING, 1), (3, OUTGOING, 3)]);
        let to = Takeover { seq: 1, root: root(1), signer: OURS };
        let rollback = crate::standby::cut_rollback(&dir, &to).unwrap();
        let checkpoint_root = engine_core::eip712::B256::repeat_byte(1);
        assert_eq!(rollback, Some(Rollback { checkpoint_seq: 1, checkpoint_root, from_ms: 1, to_ms: 3 }));
        let to = Takeover { seq: 3, root: root(3), signer: OURS };
        assert_eq!(crate::standby::cut_rollback(&dir, &to).unwrap(), None, "nothing follows the checkpoint");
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
