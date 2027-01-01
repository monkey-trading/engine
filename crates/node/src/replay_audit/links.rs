//! The rebuilt interval links of a published log, checked against its commands.
//!
//! A replay applies a rebuilt link once it has passed the link's seq, so it checks the link's signature, and its prefix
//! only while it still holds the prefix there (`Replay::apply_link`). `engine replay` then reads the log's commands
//! once more, for a log that holds a link, and holds each link to the root, the command prefix and the inputs digest
//! after its seq, and to its command's stamp. A link's seal link and points root are not checked here: a seal signs the
//! seal link at every seq and a fault proof strikes a checkpoint that names another, and an availability challenge
//! holds the points root to the log.

use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::path::Path;

use anyhow::{Context, ensure};
use engine_core::eip712::B256;

use crate::dispute::claims::LogClaims;
use crate::log::{self, Checkpoint, LogEntry};

/// Checks every rebuilt link the log at `path`, a directory or one file, holds: the root, the command prefix and the
/// inputs digest after the command at its seq, and that command's stamp, must be the link's. Returns how many links it
/// checked.
/// Error cases:
/// - the log cannot be read, or holds fewer commands than a link's seq
/// - a link signs another root, prefix, inputs digest or stamp than the log's commands give there
pub fn check(path: &Path) -> anyhow::Result<usize> {
    let link = |entry| match entry {
        LogEntry::Link(link) => Some(link.work.checkpoint),
        _ => None,
    };
    let links: Vec<Checkpoint> = if path.is_dir() {
        let jobs = std::thread::available_parallelism().unwrap_or(NonZeroUsize::MIN);
        log::try_uncommanded(path, (jobs, log::Pairing::Withheld), |entry| Ok(link(entry)))?
    } else {
        let mut links = Vec::new();
        log::read_file(path, |entry| {
            links.extend(link(entry));
            Ok(())
        })?;
        links
    };
    if links.is_empty() {
        return Ok(0);
    }
    let mut positions: Vec<u64> = links.iter().map(|link| link.seq + 1).collect();
    positions.sort_unstable();
    positions.dedup();
    let states = LogClaims::new(path).command_states(&positions)?;
    let at: BTreeMap<u64, _> = positions.iter().map(|position| position - 1).zip(states).collect();
    for link in &links {
        let (claim, inputs, _) = at[&link.seq];
        let signed = link.v3.as_ref().map(|v3| v3.inputs);
        ensure!(
            signed == Some(inputs),
            "the rebuilt link at seq {} signs inputs digest {signed:?}, the log gives {inputs}",
            link.seq
        );
        let root: B256 = link.root.parse()?;
        ensure!(
            root == claim.root,
            "the rebuilt link at seq {} signs root {root}, the log gives {}",
            link.seq,
            claim.root
        );
        let prefix = link.v3.as_ref().map(|v3| v3.prefix);
        ensure!(
            prefix == Some(claim.logged),
            "the rebuilt link at seq {} signs prefix {prefix:?}, the log holds {}",
            link.seq,
            claim.logged
        );
        let (stamp, held) = (link.v3.as_ref().map(|v3| v3.stamp), stamp_at(path, link.seq)?);
        ensure!(
            stamp == u64::try_from(held).ok(),
            "the rebuilt link at seq {} signs stamp {stamp:?}, the log's command there has {held}",
            link.seq
        );
    }
    Ok(links.len())
}

/// The stamp of the command at `seq` in the log at `path`, a directory or one file.
/// Error cases:
/// - the log cannot be read, or holds no command at `seq`
pub(crate) fn stamp_at(path: &Path, seq: u64) -> anyhow::Result<engine_core::types::Millis> {
    let mut stamp = None;
    let find = |entry| match entry {
        LogEntry::Command(command) if command.sequenced.seq == seq => {
            stamp = Some(command.sequenced.ts);
            Err(log::Stop.into())
        }
        _ => Ok(()),
    };
    let read = if path.is_dir() { log::read_from(path, seq, find) } else { log::read_file(path, find) };
    if let Err(e) = read
        && !e.is::<log::Stop>()
    {
        return Err(e);
    }
    stamp.with_context(|| format!("the log holds no command at seq {seq}, which a rebuilt link names"))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::checkpoints::Work;
    use crate::log::{Assignment, CheckpointParent, CheckpointV3, LinkEntry};
    use crate::tee::EnclaveKey;

    /// The node's latest reference log, a single file.
    fn reference() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/reference/v120.jsonl")
    }

    /// A copy of the reference log with a rebuilt link at seq 3 appended, signing `root`, `prefix`, `stamp` and
    /// `inputs`.
    fn with_link(name: &str, root: B256, prefix: B256, stamp: u64, inputs: B256) -> PathBuf {
        let dir = crate::test_support::scratch_dir(name);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("log.jsonl");
        let key = EnclaveKey::test_key();
        let v3 = CheckpointV3 {
            prefix,
            stamp,
            inputs,
            epoch: 1,
            assignment: Assignment::default(),
            seal_link: B256::ZERO,
            points: B256::ZERO,
        };
        let checkpoint = Checkpoint {
            parent: Some(CheckpointParent::default()),
            seq: 3,
            root: root.to_string(),
            signature: String::new(),
            pq_signature: None,
            signer: key.address_hex(),
            domain: None,
            deferred_withdrawals: true,
            v3: Some(v3),
        };
        let work = Work::capture(checkpoint, Default::default(), &engine_core::Engine::new());
        let link = LogEntry::Link(LinkEntry::sign(work, &key).unwrap());
        let text = std::fs::read_to_string(reference()).unwrap();
        std::fs::write(&path, format!("{text}{}\n", serde_json::to_string(&link).unwrap())).unwrap();
        path
    }

    /// A link at the root, prefix, inputs digest and stamp the log's commands give at its seq is checked; one at
    /// another of any of them is refused, naming the field.
    #[test]
    fn a_link_is_held_to_the_root_prefix_inputs_and_stamp_the_logs_commands_give() {
        assert_eq!(check(&reference()).unwrap(), 0, "a log with no link checks none");
        let (claim, inputs, _) = LogClaims::new(&reference()).command_states(&[4]).unwrap()[0];
        let stamp = u64::try_from(stamp_at(&reference(), 3).unwrap()).unwrap();
        let (root, prefix, other) = (claim.root, claim.logged, B256::repeat_byte(9));
        assert_eq!(check(&with_link("links-true", root, prefix, stamp, inputs)).unwrap(), 1);
        let cases = [
            ("links-root", (other, prefix, stamp, inputs), "signs root"),
            ("links-prefix", (root, other, stamp, inputs), "signs prefix"),
            ("links-stamp", (root, prefix, stamp + 1, inputs), "signs stamp"),
            ("links-inputs", (root, prefix, stamp, other), "signs inputs digest"),
        ];
        for (name, (root, prefix, stamp, inputs), named) in cases {
            let wrong = check(&with_link(name, root, prefix, stamp, inputs)).unwrap_err();
            assert!(wrong.to_string().contains(named), "{wrong:#}");
        }
    }
}
