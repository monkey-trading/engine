//! The artefacts the copy of the log holds at a seq, read from its segments: the first v3 checkpoint entry there, and
//! the v2 seal of the command there with the seal chain's link it signs. The chain restarts at each checkpoint entry
//! (`command_seal::checkpoint_link`) and extends over each command after it, so the link is walked from the last
//! checkpoint entry before the command, or from the log's start; a seal that does not verify against the link walked
//! is not taken.

use std::path::Path;

use alloy::primitives::B256;
use anyhow::Context;
use tracing::debug;

use crate::log::command_seal::{checkpoint_link, command_link};
use crate::log::{LogEntry, Stop, list_segments, read_file};
use crate::watch::prove::artefact::Signed;

/// What the copy holds at `seq` of the log in `dir`: its checkpoint entry and its command's seal, each as an
/// artefact, none of either where the log holds none; empty while the copy holds no segment with the seq.
/// Error cases:
/// - a segment cannot be listed or read, or holds an entry that does not parse
pub(crate) fn at_seq(dir: &Path, seq: u64) -> anyhow::Result<Vec<Signed>> {
    let files = list_segments(dir)?;
    let Some(last) = files.iter().rposition(|(first, _)| *first <= seq) else { return Ok(Vec::new()) };
    // The segment that holds the last checkpoint entry before the command at `seq`, or the first segment.
    let mut start = last;
    while start > 0 && !checkpoint_before(&files[start].1, seq)? {
        start -= 1;
    }
    let mut link = B256::ZERO;
    let mut found = Vec::new();
    let mut passed = false;
    // Through the segment after the command's, which may open with the checkpoint entry at `seq`.
    let through = (last + 1).min(files.len() - 1);
    for (_, path) in &files[start..=through] {
        let read = read_file(path, |entry| {
            match entry {
                LogEntry::Checkpoint(checkpoint) if passed && checkpoint.seq == seq && checkpoint.v3.is_some() => {
                    match Signed::entry(&checkpoint) {
                        Ok(signed) => found.push(signed),
                        Err(e) => debug!(seq, "the copy's checkpoint entry is not an artefact: {e:#}"),
                    }
                    return Err(Stop.into());
                }
                LogEntry::Checkpoint(checkpoint) if !passed => link = checkpoint_link(&checkpoint)?,
                LogEntry::Command(_) if passed => return Err(Stop.into()),
                LogEntry::Command(command) => {
                    link = command_link(link, &command)?;
                    if command.sequenced.seq == seq {
                        passed = true;
                        if let Some(seal) = &command.seal {
                            match seal.verify(seq, link).and_then(|()| Signed::seal(seq, seal, link)) {
                                Ok(signed) => found.push(signed),
                                Err(e) => debug!(seq, "the copy's seal is not an artefact: {e:#}"),
                            }
                        }
                    }
                }
                _ => {}
            }
            Ok(())
        });
        match read {
            Ok(()) => {}
            Err(e) if e.downcast_ref::<Stop>().is_some() => break,
            Err(e) => return Err(e).with_context(|| format!("reading the copy at seq {seq}")),
        }
    }
    // A rebuilt link at `seq` stands in the log after the commands since its seq, beside an entry there or not. An
    // outgoing key's entry and a link a promoted key rebuilt at the same seq are of two epochs. A link signed again in
    // a later epoch stands beside the earlier one.
    if passed {
        found.extend(links_at(&files[last..], seq)?);
    }
    Ok(found)
}

/// The rebuilt links at `seq` the segment files `files` hold, as artefacts, oldest first.
/// Error cases:
/// - a segment cannot be read, or an entry does not parse
fn links_at(files: &[(u64, std::path::PathBuf)], seq: u64) -> anyhow::Result<Vec<Signed>> {
    let mut found = Vec::new();
    for (_, path) in files {
        read_file(path, |entry| {
            if let LogEntry::Link(link) = entry
                && link.work.checkpoint.seq == seq
                && link.work.checkpoint.v3.is_some()
            {
                match Signed::entry(&link.work.checkpoint) {
                    Ok(signed) => found.push(signed),
                    Err(e) => debug!(seq, "the copy's rebuilt link is not an artefact: {e:#}"),
                }
            }
            Ok(())
        })
        .with_context(|| format!("reading the copy for links at seq {seq}"))?;
    }
    Ok(found)
}

/// Whether the segment at `path` holds a checkpoint entry before the command at `seq`.
/// Error cases:
/// - the segment cannot be read, or an entry does not parse
fn checkpoint_before(path: &Path, seq: u64) -> anyhow::Result<bool> {
    let mut found = false;
    let read = read_file(path, |entry| match entry {
        LogEntry::Command(command) if command.sequenced.seq >= seq => Err(Stop.into()),
        LogEntry::Checkpoint(_) => {
            found = true;
            Ok(())
        }
        _ => Ok(()),
    });
    match read {
        Ok(()) => Ok(found),
        Err(e) if e.downcast_ref::<Stop>().is_some() => Ok(found),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use engine_core::Engine;
    use engine_core::command::Command;

    use super::*;
    use crate::test_support::{TestSequencer, log_entries, scratch_dir};
    use crate::watch::prove::artefact::Kind;

    /// The seal chain's link the seal of the command at each seq signs, walked over the whole log apart from `at_seq`.
    fn links(dir: &Path) -> Vec<(u64, B256)> {
        let mut link = B256::ZERO;
        let mut links = Vec::new();
        for entry in log_entries(dir) {
            match entry {
                LogEntry::Checkpoint(checkpoint) => link = checkpoint_link(&checkpoint).unwrap(),
                LogEntry::Command(command) => {
                    link = command_link(link, &command).unwrap();
                    links.push((command.sequenced.seq, link));
                }
                _ => {}
            }
        }
        links
    }

    #[tokio::test]
    async fn the_copy_holds_each_commands_seal_over_the_link_its_chain_walks_to_and_a_v3_entry_at_its_seq() {
        let dir = scratch_dir("watch-prove-copy");
        let node = TestSequencer::start(&dir, 1024);
        for _ in 0..20 {
            node.submit(Command::Tick).await;
        }
        node.stop().await;
        let links = links(&dir);
        let (last, _) = *links.last().unwrap();
        // Every seq, across segment and checkpoint boundaries, gives its seal over the link the chain walks to there.
        for (seq, link) in &links {
            let held = at_seq(&dir, *seq).unwrap();
            assert_eq!(held.len(), 1, "seq {seq} holds its seal alone, its checkpoint entries being v1: {held:?}");
            assert_eq!((held[0].kind, held[0].seq, held[0].seal_link), (Kind::Seal, *seq, Some(*link)));
        }
        assert!(at_seq(&dir, last + 1).unwrap().is_empty(), "a seq the copy has not reached holds nothing");

        // A v3 checkpoint entry after the last command is taken beside its seal.
        let mut entry = log_entries(&dir)
            .into_iter()
            .rev()
            .find_map(|entry| match entry {
                LogEntry::Checkpoint(checkpoint) => Some(checkpoint),
                _ => None,
            })
            .unwrap();
        entry.seq = last;
        entry.parent = Some(crate::log::CheckpointParent::default());
        entry.pq_signature = Some(engine_wire::encode_pq_signature(&[7; engine_wire::PQ_SIGNATURE_BYTES]));
        entry.v3 = Some(crate::log::CheckpointV3 {
            prefix: B256::repeat_byte(1),
            stamp: 1,
            inputs: B256::ZERO,
            epoch: 0,
            assignment: crate::log::Assignment { turn: 0, position: 0, release: B256::ZERO, generation: 0 },
            seal_link: B256::repeat_byte(2),
            points: B256::ZERO,
        });
        let (_, segment) = list_segments(&dir).unwrap().pop().unwrap();
        let mut line = serde_json::to_vec(&LogEntry::Checkpoint(entry.clone())).unwrap();
        line.push(b'\n');
        std::fs::OpenOptions::new().append(true).open(segment).unwrap().write_all(&line).unwrap();
        let held = at_seq(&dir, last).unwrap();
        let kinds: Vec<Kind> = held.iter().map(|artefact| artefact.kind).collect();
        assert_eq!(kinds, [Kind::Seal, Kind::Checkpoint]);
        assert_eq!(held[1], Signed::entry(&entry).unwrap());
        assert_eq!(held[1].prefix, Some(B256::repeat_byte(1)));

        // A rebuilt link at the seq, logged after the entry, and the same link signed again in a later epoch are each
        // taken too, oldest first.
        let mut linked = Vec::new();
        for epoch in [1, 2] {
            let checkpoint = crate::log::Checkpoint {
                v3: Some(crate::log::CheckpointV3 { epoch, ..entry.v3.unwrap() }),
                ..entry.clone()
            };
            let work = crate::checkpoints::Work::capture(checkpoint.clone(), Default::default(), &Engine::new());
            let link = crate::log::LinkEntry::sign(work, &crate::tee::EnclaveKey::test_key()).unwrap();
            let mut line = serde_json::to_vec(&LogEntry::Link(link)).unwrap();
            line.push(b'\n');
            let (_, segment) = list_segments(&dir).unwrap().pop().unwrap();
            std::fs::OpenOptions::new().append(true).open(segment).unwrap().write_all(&line).unwrap();
            linked.push(Signed::entry(&checkpoint).unwrap());
            let held = at_seq(&dir, last).unwrap();
            assert_eq!(held[2..], linked[..], "the links at the seq after epoch {epoch}'s");
        }
    }
}
