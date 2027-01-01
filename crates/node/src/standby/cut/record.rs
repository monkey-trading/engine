//! The rollback that a cut back to a checkpoint makes. It is kept beside the copy from before the cut until the log
//! records it. A start that resumes from the cut sequences it first (`Sequencer::resume_kept_rollback`). So every market
//! still reopens through its rollback window after a crash anywhere between the cut and that record. It does so too
//! after a standby's cut before the start under the new key.
//!
//! The record is host storage, so it is honoured only where the copy holds its anchor. That is a checkpoint at its
//! root, as an entry or a rebuilt link. Where the copy holds none at that seq, as after a promotion's cut, it is a seal
//! the copy holds there. The command there must carry the record's stamp, with nothing but the node's own admin
//! commands after it. A host that forges a record can then at most hold the markets in a window and name its span, as
//! stopping the node would.

use std::cmp::Ordering;
use std::path::Path;

use anyhow::Context;
use engine_core::command::{Command, Sequenced};
use engine_core::eip712::B256;
use engine_core::pre_open::Rollback;
use tracing::error;

use crate::checkpoints::Takeover;
use crate::log::{LogEntry, Offset, SegmentedLog};
use crate::standby::cut::sync;

/// The file beside the copy holding a rollback its log has yet to record.
const RECORD: &str = "rollback.json";

/// The root a promotion's rollback carries on disk until its start takes the cut copy's state root at the seal from its
/// replica (`named_rollback`): a record that still names none never stands.
const ROOT_UNKNOWN: B256 = B256::ZERO;

/// Whether `rollback` is a promotion's cut that names no root: one whose start never took it up, which never stands.
pub(crate) fn unnamed(rollback: &Rollback) -> bool {
    rollback.checkpoint_root == ROOT_UNKNOWN
}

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

/// `rollback` as a promoted start records it: when its replica ends at the record's seq `tip`, with that state root,
/// `root`, whatever the file names, kept beside the copy in `dir` for every later start; otherwise as it is.
/// Error cases:
/// - the record cannot be rewritten
pub(crate) fn named_rollback(
    dir: &Path,
    rollback: Rollback,
    tip: Option<u64>,
    root: impl FnOnce() -> B256,
) -> anyhow::Result<Rollback> {
    if tip != Some(rollback.checkpoint_seq) {
        return Ok(rollback);
    }
    let named = Rollback { checkpoint_root: root(), ..rollback };
    mark_rollback(dir, named.clone())?;
    Ok(named)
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
    let to_ms = kept_rollback(dir)?.map_or(rollback.to_ms, |held| held.to_ms.max(rollback.to_ms));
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

/// `pending_rollback` for a start: a record that cannot be read or does not parse stops the start under Critical
/// `rollback_record_unreadable`, as the markets would otherwise resume with no pre-open window.
/// Error cases:
/// - as `pending_rollback`
pub(crate) fn kept_rollback(dir: &Path) -> anyhow::Result<Option<Rollback>> {
    pending_rollback(dir).inspect_err(|e| error!(alert = "rollback_record_unreadable", "refusing to serve: {e:#}"))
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
    /// The log holds its checkpoint as it names it, or where it holds none at its seq a seal there and a root, with
    /// only the node's own unsigned admin commands after it, which a start queues ahead of the record (an
    /// activation, a genesis): it describes the cut this log came from.
    Stands,
    /// The log holds its anchor as `Stands` describes and has gone on past it without recording it, as when the
    /// resumption came under a version that records none, or no longer holds the anchor's segment on this host.
    Overtaken,
    /// The log holds no anchor `Stands` describes, or the command there has another stamp.
    Refused,
}

/// How `rollback` stands against the log in `dir`: whether the log holds its checkpoint at its seq and root, as an
/// entry or a rebuilt link, or, where it holds none at that seq, as after a promotion's cut, a `pq` seal there and a
/// root, the command there stamped at its start, and what follows it. A record that stands has its anchor at the log's
/// tip, in the segment the local window never removes, so a log whose segments on this host start after the anchor has
/// gone on past it.
/// Error cases:
/// - the log cannot be read from the checkpoint's command on, but for a segment no longer on this host
pub(crate) fn rollback_standing(dir: &Path, rollback: &Rollback) -> anyhow::Result<Standing> {
    let (mut stamped, mut only_admin) = (false, true);
    // Whether the log holds a checkpoint at the seq, and one at its root; whether it holds a seal there.
    let (mut checkpoint, mut root_held, mut sealed) = (false, false, false);
    let root = rollback.checkpoint_root.to_string();
    let read = SegmentedLog::open_from(dir, Offset::start_of(rollback.checkpoint_seq), |entry| {
        match entry {
            LogEntry::Command(command) if command.sequenced.seq == rollback.checkpoint_seq => {
                stamped = command.sequenced.ts == rollback.from_ms;
            }
            LogEntry::Command(command) if command.sequenced.seq > rollback.checkpoint_seq => {
                only_admin &= matches!(command.sequenced.cmd, Command::Admin(_));
            }
            LogEntry::Checkpoint(held) if held.seq == rollback.checkpoint_seq => {
                (checkpoint, root_held) = (true, root_held || held.root.eq_ignore_ascii_case(&root));
            }
            // A cut to a rebuilt link puts the link after its command.
            LogEntry::Link(link) if link.work.checkpoint.seq == rollback.checkpoint_seq => {
                let held = &link.work.checkpoint.root;
                (checkpoint, root_held) = (true, root_held || held.eq_ignore_ascii_case(&root));
            }
            LogEntry::Pq(seal) if seal.seq == rollback.checkpoint_seq => sealed = true,
            _ => {}
        }
        Ok(())
    });
    match read {
        Err(e) if e.is::<crate::log::NotLocal>() => return Ok(Standing::Overtaken),
        read => drop(read?),
    }
    // A checkpoint at the seq holds the record to its root; without one, a promotion's cut, a seal and a root stand.
    let anchored = if checkpoint { root_held } else { sealed && rollback.checkpoint_root != ROOT_UNKNOWN };
    Ok(match (stamped && anchored, only_admin) {
        (false, _) => Standing::Refused,
        (true, true) => Standing::Stands,
        (true, false) => Standing::Overtaken,
    })
}

#[cfg(test)]
mod tests {
    use engine_core::command::AdminCommand;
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

    /// A promotion's rollback keeps the span its cut drops with no root; a start whose replica ends at its seq names the
    /// replica's root and keeps it beside the copy, and one whose replica ends elsewhere leaves the record as it is.
    #[test]
    fn a_promotions_record_keeps_its_span_and_takes_its_root_from_a_replica_at_its_seq() {
        let dir = log("rollback-record-promotion", &[], None, true);
        keep_seal_rollback(&dir, 0).unwrap();
        let kept = pending_rollback(&dir).unwrap().expect("commands follow seq 0");
        assert_eq!(kept, Rollback { checkpoint_seq: 0, checkpoint_root: B256::ZERO, from_ms: 0, to_ms: 1 });
        let elsewhere = named_rollback(&dir, kept.clone(), Some(3), || panic!("read at another seq")).unwrap();
        assert_eq!(elsewhere, kept);
        assert_eq!(named_rollback(&dir, kept.clone(), None, || panic!("read with no tip")).unwrap(), kept);
        assert_eq!(pending_rollback(&dir).unwrap(), Some(kept.clone()), "nothing is rewritten");
        let named = named_rollback(&dir, kept.clone(), Some(0), || B256::repeat_byte(5)).unwrap();
        assert_eq!(named, Rollback { checkpoint_root: B256::repeat_byte(5), ..kept });
        assert_eq!(pending_rollback(&dir).unwrap(), Some(named), "kept for every later start");
        let whole = log("rollback-record-whole", &[], None, true);
        keep_seal_rollback(&whole, 1).unwrap();
        assert_eq!(pending_rollback(&whole).unwrap(), None, "a cut that drops nothing keeps nothing");
    }

    /// A rollback to a log's last command stands on a checkpoint there by its root and, where the log holds none, as
    /// after a promotion's cut, on a seal there and a root: a record naming no root, or only a seal at another seq,
    /// never stands.
    #[test]
    fn a_record_stands_on_a_checkpoints_root_or_where_none_is_on_a_seal_and_a_root() {
        let standing = |label: &str, sealed: Option<u64>, checkpoint: bool, root: u8| {
            let rollback = Rollback { checkpoint_root: B256::repeat_byte(root), ..rollback(1, 1, 9) };
            rollback_standing(&log(label, &[], sealed, checkpoint), &rollback).unwrap()
        };
        assert_eq!(standing("rollback-record-root", Some(1), true, 1), Standing::Stands, "the checkpoint's root");
        assert_eq!(standing("rollback-record-other-root", Some(1), true, 3), Standing::Refused, "a seal is no root");
        assert_eq!(standing("rollback-record-seal-root", Some(1), false, 3), Standing::Stands, "the seal anchors it");
        assert_eq!(standing("rollback-record-seal", Some(1), false, 0), Standing::Refused, "no root is named");
        assert_eq!(standing("rollback-record-neither", None, false, 3), Standing::Refused, "no seal, no checkpoint");
        assert_eq!(standing("rollback-record-other-seq", Some(0), false, 3), Standing::Refused, "a seal elsewhere");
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
