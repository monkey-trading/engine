//! The rollback a cut back to a checkpoint makes, kept beside the copy from before the cut until the log records it:
//! a start that resumes from the cut sequences it first (`Sequencer::resume_kept_rollback`), so a crash anywhere
//! between the cut and that record, or a standby's cut before the start under the new key, still reopens every
//! market through its rollback window. The record is host storage: it is honoured only for a checkpoint the copy
//! holds, at the stamp its command carries, with nothing but the node's own admin commands after it, so a host that
//! forges one can at most hold the markets in a window, as stopping the node would.

use std::cmp::Ordering;
use std::path::Path;

use anyhow::Context;
use engine_core::command::{Command, Sequenced};
use engine_core::pre_open::Rollback;

use crate::checkpoints::Takeover;
use crate::log::{LogEntry, Offset, SegmentedLog};
use crate::standby::cut::sync;

/// The file beside the copy holding a rollback its log has yet to record.
const RECORD: &str = "rollback.json";

/// The rollback cutting the log in `dir` back to the checkpoint `to` names makes: that checkpoint, and the sequenced
/// time from its command's stamp to the stamp of the last command after it, which the cut drops; `None` when it
/// drops no command. Read from the checkpoint's command on, as a takeover's cut is decided
/// (`node::keys::cut_to_finalized_anchor`).
/// Error cases:
/// - the log cannot be read from the checkpoint's command on, holds no command at its seq while it holds commands
///   after it, or the checkpoint's root is not a 32-byte hex root
pub(crate) fn cut_rollback(dir: &Path, to: &Takeover) -> anyhow::Result<Option<Rollback>> {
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
    /// The log holds its checkpoint as it names it, with only the node's own unsigned admin commands after it, which a
    /// start queues ahead of the record (an activation, a genesis): it describes the cut this log came from.
    Stands,
    /// The log holds its checkpoint as it names it and has gone on past it without recording it, as when the
    /// resumption came under a version that records none.
    Overtaken,
    /// The log holds no checkpoint at its seq and root, or the command there has another stamp.
    Refused,
}

/// How `rollback` stands against the log in `dir`: whether the log holds its checkpoint at its seq and root, the
/// command there stamped at its start, and what follows it.
/// Error cases:
/// - the log cannot be read from the checkpoint's command on
pub(crate) fn rollback_standing(dir: &Path, rollback: &Rollback) -> anyhow::Result<Standing> {
    let (mut stamped, mut checkpointed, mut only_admin) = (false, false, true);
    let root = rollback.checkpoint_root.to_string();
    SegmentedLog::open_from(dir, Offset::start_of(rollback.checkpoint_seq), |entry| {
        match entry {
            LogEntry::Command(command) if command.sequenced.seq == rollback.checkpoint_seq => {
                stamped = command.sequenced.ts == rollback.from_ms;
            }
            LogEntry::Command(command) if command.sequenced.seq > rollback.checkpoint_seq => {
                only_admin &= matches!(command.sequenced.cmd, Command::Admin(_));
            }
            LogEntry::Checkpoint(checkpoint) if checkpoint.seq == rollback.checkpoint_seq => {
                checkpointed |= checkpoint.root.eq_ignore_ascii_case(&root);
            }
            _ => {}
        }
        Ok(())
    })?;
    Ok(match (stamped && checkpointed, only_admin) {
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
        let dir = log("rollback-record-stands", std::slice::from_ref(&admin));
        let standing = |rollback: &Rollback| rollback_standing(&dir, rollback).unwrap();
        assert_eq!(standing(&rollback(1, 1, 7)), Standing::Stands);
        let other_root = Rollback { checkpoint_root: B256::repeat_byte(9), ..rollback(1, 1, 7) };
        assert_eq!(standing(&other_root), Standing::Refused, "another root");
        assert_eq!(standing(&rollback(1, 0, 7)), Standing::Refused, "another stamp");
        assert_eq!(standing(&rollback(0, 0, 7)), Standing::Refused, "no checkpoint at the seq");
        let dir = log("rollback-record-traded", &[admin, Command::Tick]);
        let standing = rollback_standing(&dir, &rollback(1, 1, 7)).unwrap();
        assert_eq!(standing, Standing::Overtaken, "a command the node did not queue first");
    }

    // ── Helpers ──

    /// The rollback to the checkpoint at `seq`, rooted at bytes of `seq`, from `from_ms` to `to_ms`.
    fn rollback(seq: u64, from_ms: i64, to_ms: i64) -> Rollback {
        let checkpoint_root = B256::repeat_byte(u8::try_from(seq).unwrap());
        Rollback { checkpoint_seq: seq, checkpoint_root, from_ms, to_ms }
    }

    /// A log in a directory named for `label`: ticks at seqs 0 and 1, each stamped its seq, a checkpoint after seq 1
    /// rooted at bytes of 1, then `after`.
    fn log(label: &str, after: &[Command]) -> std::path::PathBuf {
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
            if seq == 1 {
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
