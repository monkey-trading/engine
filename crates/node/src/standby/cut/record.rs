//! The rollback a cut back to a checkpoint makes, kept beside the copy from before the cut until the log records it:
//! a start that resumes from the cut sequences it first (`Sequencer::resume_kept_rollback`), so a crash anywhere
//! between the cut and that record, or a standby's cut before the start under the new key, still reopens every
//! market through its rollback window. The record is host storage: it is honoured only for a checkpoint the copy
//! holds at its root, or for a promotion's cut, which names a root of none, a seal the copy holds at its seq, at the
//! stamp its command carries, with nothing but the node's own admin commands after it, so a host that forges one can
//! at most hold the markets in a window and name its span, as stopping the node would.

use std::cmp::Ordering;
use std::path::Path;

use anyhow::Context;
use engine_core::command::{Command, Sequenced};
use engine_core::eip712::B256;
use engine_core::pre_open::Rollback;

use crate::checkpoints::Takeover;
use crate::log::{LogEntry, Offset, SegmentedLog};
use crate::standby::cut::sync;

/// The file beside the copy holding a rollback its log has yet to record.
const RECORD: &str = "rollback.json";

/// The root a promotion's rollback carries on disk: the cut copy's state root at the seal is not known until it
/// replays, so the start that records the rollback takes it from its replica (`with_state_root`), never from the file.
const ROOT_UNKNOWN: B256 = B256::ZERO;

/// The rollback cutting the log in `dir` back to the checkpoint `to` names makes: that checkpoint, and the sequenced
/// time from its command's stamp to the stamp of the last command after it, which the cut drops; `None` when it
/// drops no command. Read from the checkpoint's command on, as a takeover's cut is decided
/// (`node::keys::cut_to_finalized_anchor`).
/// Error cases:
/// - the log cannot be read from the checkpoint's command on, holds no command at its seq while it holds commands
///   after it, or the checkpoint's root is not a 32-byte hex root
pub(crate) fn cut_rollback(dir: &Path, to: &Takeover) -> anyhow::Result<Option<Rollback>> {
    let Some((from_ms, to_ms)) = dropped_span(dir, to.seq)? else { return Ok(None) };
    let checkpoint_root = to.root.parse().with_context(|| format!("the vault's checkpoint root {}", to.root))?;
    Ok(Some(Rollback { checkpoint_seq: to.seq, checkpoint_root, from_ms, to_ms }))
}

/// The sequenced time from the stamp of the command at `seq` to the stamp of the last command after it, which a cut
/// back to `seq` drops; `None` when no command follows.
/// Error cases:
/// - the log cannot be read from `seq` on, or holds commands after `seq` but none at it
fn dropped_span(dir: &Path, seq: u64) -> anyhow::Result<Option<(i64, i64)>> {
    let (mut from_ms, mut to_ms) = (None, None);
    SegmentedLog::open_from(dir, Offset::start_of(seq), |entry| {
        if let LogEntry::Command(command) = entry {
            let Sequenced { seq: at, ts, .. } = command.sequenced;
            match at.cmp(&seq) {
                Ordering::Equal => from_ms = Some(ts),
                Ordering::Greater => to_ms = Some(ts),
                Ordering::Less => {}
            }
        }
        Ok(())
    })?;
    let Some(to_ms) = to_ms else { return Ok(None) };
    let from_ms = from_ms.with_context(|| format!("the log holds commands after seq {seq} but none at it"))?;
    Ok(Some((from_ms, to_ms)))
}

/// Keeps the rollback a promotion's cut back to the command at `seq`, its predecessor's last seal, makes beside the
/// copy in `dir`, if the cut drops a command: called before the cut runs. The record carries no root (`ROOT_UNKNOWN`).
/// Error cases:
/// - as `dropped_span` and `mark_rollback`
pub(crate) fn keep_seal_rollback(dir: &Path, seq: u64) -> anyhow::Result<()> {
    let Some((from_ms, to_ms)) = dropped_span(dir, seq)? else { return Ok(()) };
    mark_rollback(dir, Rollback { checkpoint_seq: seq, checkpoint_root: ROOT_UNKNOWN, from_ms, to_ms })
}

/// `rollback` with the state root of the copy a promoted start resumes from, `root`, when the record names no root and
/// the copy ends at its seq `tip`; otherwise as it is. `root` is read only then.
pub(crate) fn with_state_root(rollback: Rollback, tip: Option<u64>, root: impl FnOnce() -> B256) -> Rollback {
    if rollback.checkpoint_root == ROOT_UNKNOWN && tip == Some(rollback.checkpoint_seq) {
        return Rollback { checkpoint_root: root(), ..rollback };
    }
    rollback
}

/// Keeps the rollback cutting the log in `dir` back to `to` makes beside it (`cut_rollback`, `mark_rollback`), if
/// the cut drops a command: called before the cut runs.
/// Error cases:
/// - as `cut_rollback` and `mark_rollback`
pub(crate) fn keep_rollback(dir: &Path, to: &Takeover) -> anyhow::Result<()> {
    match cut_rollback(dir, to)? {
        Some(rollback) => mark_rollback(dir, rollback),
        None => Ok(()),
    }
}

/// Keeps `rollback` beside the copy in `dir`, published whole and synced before the cut it names runs, over a
/// rollback an earlier cut left there: the later cut's checkpoint, with the span running to the later of the two
/// ends, as the earlier cut dropped commands after what this one keeps.
/// Error cases:
/// - a record already there cannot be read, or the record cannot be written, synced or published
pub(crate) fn mark_rollback(dir: &Path, rollback: Rollback) -> anyhow::Result<()> {
    let to_ms = pending_rollback(dir)?.map_or(rollback.to_ms, |held| held.to_ms.max(rollback.to_ms));
    let record = Rollback { to_ms, ..rollback };
    let staged = dir.join(format!("{RECORD}.staging"));
    std::fs::write(&staged, serde_json::to_vec(&record).context("encoding the rollback record")?)
        .context("writing the rollback record")?;
    std::fs::File::open(&staged)?.sync_all().context("syncing the rollback record")?;
    std::fs::rename(&staged, dir.join(RECORD)).context("publishing the rollback record")?;
    sync(dir)
}

/// The rollback the copy in `dir` keeps, if any.
/// Error cases:
/// - the record cannot be read or does not parse
pub(crate) fn pending_rollback(dir: &Path) -> anyhow::Result<Option<Rollback>> {
    match std::fs::read(dir.join(RECORD)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        read => {
            let bytes = read.context("reading the rollback record")?;
            serde_json::from_slice(&bytes).map(Some).context("parsing the rollback record")
        }
    }
}

/// Removes the rollback record beside the copy in `dir`, once its log records it or it does not stand.
/// Error cases:
/// - the record cannot be removed, or the directory synced
pub(crate) fn clear_rollback(dir: &Path) -> anyhow::Result<()> {
    match std::fs::remove_file(dir.join(RECORD)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        removed => removed.context("removing the rollback record")?,
    }
    sync(dir)
}

/// How a rollback kept beside a copy stands against the log in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Standing {
    /// The log holds its checkpoint as it names it, or for a record naming no root a checkpoint or seal at its seq, with
    /// only the node's own unsigned admin commands after it, which a start queues ahead of the record (an
    /// activation, a genesis): it describes the cut this log came from.
    Stands,
    /// The log holds its anchor as `Stands` describes and has gone on past it without recording it, as when the
    /// resumption came under a version that records none.
    Overtaken,
    /// The log holds no anchor `Stands` describes, or the command there has another stamp.
    Refused,
}

/// How `rollback` stands against the log in `dir`: whether the log holds its checkpoint at its seq and root, or, where
/// it names none, as a promotion's cut does, a checkpoint or a `pq` seal at its seq, the command there stamped at
/// its start, and what follows it.
/// Error cases:
/// - the log cannot be read from the checkpoint's command on
pub(crate) fn rollback_standing(dir: &Path, rollback: &Rollback) -> anyhow::Result<Standing> {
    let (mut stamped, mut only_admin) = (false, true);
    // Whether the log holds a checkpoint at the seq, and one at its root; whether it holds a seal there.
    let (mut checkpoint, mut root_held, mut sealed) = (false, false, false);
    let root = rollback.checkpoint_root.to_string();
    let root_unknown = rollback.checkpoint_root == ROOT_UNKNOWN;
    SegmentedLog::open_from(dir, Offset::start_of(rollback.checkpoint_seq), |entry| {
        match entry {
            LogEntry::Command(command) if command.sequenced.seq == rollback.checkpoint_seq => {
                stamped = command.sequenced.ts == rollback.from_ms;
            }
            LogEntry::Command(command) if command.sequenced.seq > rollback.checkpoint_seq => {
                only_admin &= matches!(command.sequenced.cmd, Command::Admin(_));
            }
            LogEntry::Checkpoint(held) if held.seq == rollback.checkpoint_seq => {
                (checkpoint, root_held) = (true, root_held || root_unknown || held.root.eq_ignore_ascii_case(&root));
            }
            LogEntry::Pq(seal) if seal.seq == rollback.checkpoint_seq => sealed = true,
            _ => {}
        }
        Ok(())
    })?;
    // A root the record names must be a checkpoint's; one it does not, a promotion's, is anchored by either.
    let anchored = if root_unknown { checkpoint || sealed } else { root_held };
    Ok(match (stamped && anchored, only_admin) {
        (false, _) => Standing::Refused,
        (true, true) => Standing::Stands,
        (true, false) => Standing::Overtaken,
    })
}

#[cfg(test)]
mod tests {
    use engine_core::command::AdminCommand;
    use engine_core::eip712::B256;
    use engine_core::protocol::ProtocolVersion;

    use super::*;
    use crate::log::{Checkpoint, CommandEntry, Manifest};
    use crate::test_support::scratch_dir;

    /// A later cut keeps its own checkpoint and runs the span to the later end of the two; the record goes once
    /// cleared.
    #[test]
    fn a_later_cut_keeps_its_checkpoint_and_the_later_end() {
        let dir = scratch_dir("rollback-record-merge");
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(pending_rollback(&dir).unwrap(), None);
        mark_rollback(&dir, rollback(5, 5, 9)).unwrap();
        mark_rollback(&dir, rollback(2, 2, 4)).unwrap();
        assert_eq!(pending_rollback(&dir).unwrap(), Some(rollback(2, 2, 9)));
        clear_rollback(&dir).unwrap();
        clear_rollback(&dir).unwrap();
        assert_eq!(pending_rollback(&dir).unwrap(), None);
    }

    /// A record stands only for a checkpoint the log holds at its root, stamped as the record says, with nothing
    /// after it but the node's own admin commands; one the log has gone on past is overtaken, and any other refused.
    #[test]
    fn a_record_stands_only_for_its_checkpoint_with_admin_commands_after_it_and_is_overtaken_by_trading() {
        let admin = Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST });
        let dir = log("rollback-record-stands", std::slice::from_ref(&admin), None, true);
        let standing = |rollback: &Rollback| rollback_standing(&dir, rollback).unwrap();
        assert_eq!(standing(&rollback(1, 1, 7)), Standing::Stands);
        let other_root = Rollback { checkpoint_root: B256::repeat_byte(9), ..rollback(1, 1, 7) };
        assert_eq!(standing(&other_root), Standing::Refused, "another root");
        assert_eq!(standing(&rollback(1, 0, 7)), Standing::Refused, "another stamp");
        assert_eq!(standing(&rollback(0, 0, 7)), Standing::Refused, "no checkpoint at the seq");
        let dir = log("rollback-record-traded", &[admin, Command::Tick], None, true);
        let standing = rollback_standing(&dir, &rollback(1, 1, 7)).unwrap();
        assert_eq!(standing, Standing::Overtaken, "a command the node did not queue first");
    }

    /// A promotion's rollback keeps the span its cut drops with no root, which a start takes from the replica it
    /// resumes from, only when the replica ends at the record's seq.
    #[test]
    fn a_promotions_record_keeps_its_span_and_takes_its_root_from_a_replica_at_its_seq() {
        let dir = log("rollback-record-promotion", &[], None, true);
        keep_seal_rollback(&dir, 0).unwrap();
        let kept = pending_rollback(&dir).unwrap().expect("commands follow seq 0");
        assert_eq!(kept, Rollback { checkpoint_seq: 0, checkpoint_root: B256::ZERO, from_ms: 0, to_ms: 1 });
        let root = || B256::repeat_byte(5);
        let named = with_state_root(kept.clone(), Some(0), root);
        assert_eq!(named, Rollback { checkpoint_root: root(), ..kept.clone() });
        assert_eq!(with_state_root(kept.clone(), Some(3), || panic!("read at another seq")), kept);
        assert_eq!(with_state_root(kept.clone(), None, || panic!("read with no tip")), kept);
        assert_eq!(with_state_root(named.clone(), Some(0), || panic!("read for a known root")), named);
        let whole = log("rollback-record-whole", &[], None, true);
        keep_seal_rollback(&whole, 1).unwrap();
        assert_eq!(pending_rollback(&whole).unwrap(), None, "a cut that drops nothing keeps nothing");
    }

    /// A rollback to a log's last command stands on a checkpoint there by its root; one naming no root, as a promotion's
    /// does, on a checkpoint or a seal there; a root the log's checkpoint lacks is refused whatever seals it holds.
    #[test]
    fn a_record_naming_no_root_stands_on_a_seal_and_one_naming_a_root_on_its_checkpoint() {
        let standing = |label: &str, sealed: Option<u64>, checkpoint: bool, root: u8| {
            let rollback = Rollback { checkpoint_root: B256::repeat_byte(root), ..rollback(1, 1, 9) };
            rollback_standing(&log(label, &[], sealed, checkpoint), &rollback).unwrap()
        };
        assert_eq!(standing("rollback-record-root", Some(1), true, 1), Standing::Stands, "the checkpoint's root");
        assert_eq!(standing("rollback-record-other-root", Some(1), true, 3), Standing::Refused, "a seal is no root");
        assert_eq!(
            standing("rollback-record-seal-root", Some(1), false, 3),
            Standing::Refused,
            "a root with no checkpoint"
        );
        assert_eq!(standing("rollback-record-seal", Some(1), false, 0), Standing::Stands, "the seal anchors it");
        assert_eq!(standing("rollback-record-unknown", None, true, 0), Standing::Stands, "a checkpoint anchors it");
        assert_eq!(standing("rollback-record-neither", None, false, 0), Standing::Refused, "no seal, no checkpoint");
        assert_eq!(
            standing("rollback-record-other-seq", Some(0), false, 0),
            Standing::Refused,
            "a seal at another seq"
        );
    }

    // ── Helpers ──

    /// The rollback to the checkpoint at `seq`, rooted at bytes of `seq`, from `from_ms` to `to_ms`.
    fn rollback(seq: u64, from_ms: i64, to_ms: i64) -> Rollback {
        let checkpoint_root = B256::repeat_byte(u8::try_from(seq).unwrap());
        Rollback { checkpoint_seq: seq, checkpoint_root, from_ms, to_ms }
    }

    /// A log in a directory named for `label`: ticks at seqs 0 and 1, each stamped its seq, a checkpoint after seq 1
    /// rooted at bytes of 1 if `checkpoint`, then `after`; with a `pq` seal after the command at `sealed`.
    fn log(label: &str, after: &[Command], sealed: Option<u64>, checkpoint: bool) -> std::path::PathBuf {
        let dir = scratch_dir(label);
        let manifest = tokio::sync::watch::channel(Manifest::default()).0;
        let mut writer = SegmentedLog::open(&dir, |_| Ok(())).unwrap().into_writer(64, manifest).unwrap();
        let commands = [Command::Tick, Command::Tick].into_iter().chain(after.iter().cloned());
        for (seq, cmd) in commands.enumerate() {
            let seq = u64::try_from(seq).unwrap();
            let sequenced = Sequenced { seq, ts: i64::try_from(seq).unwrap(), cmd };
            writer
                .append(&LogEntry::Command(CommandEntry { sequenced, events: Some(Vec::new()), seal: None }))
                .unwrap();
            if sealed == Some(seq) {
                let signer = engine_core::types::AccountId([0x11; 20]);
                let domain =
                    crate::log::CheckpointDomain { chain_id: 1, vault: engine_core::types::AccountId([0; 20]) };
                let (link, prefix) = (B256::ZERO, B256::ZERO);
                let seal =
                    crate::log::PqSeal { signer, domain, seq, link, prefix, previous: None, signature: String::new() };
                writer.append(&LogEntry::Pq(seal)).unwrap();
            }
            if seq == 1 && checkpoint {
                let checkpoint = Checkpoint {
                    parent: None,
                    seq,
                    root: format!("0x{}", hex::encode([1u8; 32])),
                    signature: format!("0x{}", "00".repeat(65)),
                    signer: engine_core::types::AccountId([0x11; 20]).to_string(),
                    domain: None,
                    pq_signature: None,
                    deferred_withdrawals: false,
                    v3: None,
                };
                writer.append(&LogEntry::Checkpoint(checkpoint)).unwrap();
            }
        }
        writer.flush().unwrap();
        dir
    }
}
