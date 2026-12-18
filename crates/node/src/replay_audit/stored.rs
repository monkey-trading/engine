//! `engine replay --custody-config`'s check of what the vault stored of each v3 checkpoint: every v3 checkpoint entry
//! of the log at a seq the checkpoint store took a checkpoint at, at or before its finalized latest, holds every field
//! the store keeps there (`StoredCheckpoint::check`). The replay has checked each entry against itself, so a match
//! ties the store's fields to the replay. An entry at a seq the store took none at, one the vault refused for good or
//! a checkpoint past the finalized one, is counted unposted.

use std::fmt;
use std::path::Path;

use futures_util::{StreamExt, TryStreamExt, stream};

use crate::checkpoints::{CheckpointChain, View};
use crate::log::LogEntry;

/// How many stored checkpoints the check reads at once.
const READS_IN_FLIGHT: usize = 8;

/// What the check found: the v3 entries whose fields match the store's, and those the store took no checkpoint at.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct StoredReport {
    pub matched: usize,
    pub unposted: usize,
}

impl fmt::Display for StoredReport {
    /// One line: the counts.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "v3 checkpoints: {} match the vault's stored fields; {} the vault took none at, refused for good or not yet \
             finalized",
            self.matched, self.unposted
        )
    }
}

/// Checks the v3 checkpoint entries of the log at `path` against the store `chain` reads at its finalized block.
/// Error cases:
/// - the log cannot be read, a read fails, or a stored checkpoint differs from the log's entry at its seq
pub(crate) async fn check(path: &Path, chain: &impl CheckpointChain) -> anyhow::Result<StoredReport> {
    let at = chain.observe(View::Finalized, &[]).await?;
    at.validate(&[])?;
    let Some(latest) = at.state.checkpoint.as_ref().map(|(seq, _)| *seq) else { return Ok(StoredReport::default()) };
    let entries = super::pq::scan(path, |entry| {
        Ok(match entry {
            LogEntry::Checkpoint(cp) if cp.v3.is_some() && cp.seq <= latest => Some(cp),
            _ => None,
        })
    })?;
    let posted: Vec<bool> = stream::iter(&entries)
        .map(|cp| {
            let at = &at;
            async move {
                let stored = chain.stored_checkpoint(at, cp.seq).await?;
                if stored.signer.is_zero() {
                    return anyhow::Ok(false);
                }
                stored.check(cp)?;
                Ok(true)
            }
        })
        .buffered(READS_IN_FLIGHT)
        .try_collect()
        .await?;
    let matched = posted.iter().filter(|posted| **posted).count();
    Ok(StoredReport { matched, unposted: posted.len() - matched })
}
