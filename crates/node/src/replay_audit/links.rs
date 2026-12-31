//! The rebuilt interval links of a published log, checked against its commands.
//!
//! A replay applies a rebuilt link once it has passed the link's seq, so it checks the link's signature, and its prefix
//! only while it still holds the prefix there (`Replay::apply_link`). `engine replay` then reads the log's commands
//! once more, for a log that holds a link, and holds each link to the root and the command prefix after its seq.

use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::path::Path;

use anyhow::ensure;
use engine_core::eip712::B256;

use crate::dispute::claims::LogClaims;
use crate::log::{self, Checkpoint, LogEntry};

/// Checks every rebuilt link the log at `path`, a directory or one file, holds: the root and the command prefix after
/// the command at its seq must be the link's. How many links it checked.
/// Error cases:
/// - the log cannot be read, or holds fewer commands than a link's seq
/// - a link signs another root or prefix than the log's commands give there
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
    let claims = LogClaims::new(path).command_claims(&positions)?;
    let at: BTreeMap<u64, _> = positions.iter().map(|position| position - 1).zip(claims).collect();
    for link in &links {
        let claim = at[&link.seq];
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
    }
    Ok(links.len())
}
