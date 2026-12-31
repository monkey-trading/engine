//! `engine replay --custody-config`'s check of what the vault stored of each v3 checkpoint: every v3 checkpoint entry
//! of the log at a seq the checkpoint store took a checkpoint at, at or before its finalized latest, holds every field
//! the store keeps there (`StoredCheckpoint::check`). The replay has checked each entry against itself, so a match
//! ties the store's fields to the replay. A seq may hold a rebuilt link beside another checkpoint, which the vault
//! refused. One of them is to hold the store's fields, and every one there is to sign the same root and prefix. An
//! entry at a seq the store took none at, one the vault refused for good or a checkpoint past the finalized one, is
//! counted unposted. A checkpoint entry the log lacks that a gap's edge proved stands for one here: the store's root,
//! prefix, inputs digest and stamp there must be the replay's.

use std::fmt;
use std::path::Path;

use futures_util::{StreamExt, TryStreamExt, stream};

use anyhow::ensure;
use engine_core::eip712::B256;

use crate::checkpoints::store::StoredCheckpoint;
use crate::checkpoints::{CheckpointChain, View};
use crate::log::{Checkpoint, LogEntry};
use crate::sequencer::replay::Proved;

/// How many stored checkpoints the check reads at once.
const READS_IN_FLIGHT: usize = 8;

/// What the check found: the v3 entries, and the proven checkpoints the log lacks, whose fields match the store's, and
/// those the store took no checkpoint at.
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
            "v3 checkpoints, and those a gap's edge proved: {} match the vault's stored fields; {} the vault took none \
             at, refused for good or not yet finalized",
            self.matched, self.unposted
        )
    }
}

/// Checks the v3 checkpoint entries of the log at `path`, and the checkpoints the log lacks that the replay `proved`,
/// against the store `chain` reads at its finalized block.
/// Error cases:
/// - the log cannot be read, a read fails, or a stored checkpoint differs from the log's entry, or the proven
///   checkpoint, at its seq
pub(crate) async fn check(
    path: &Path,
    chain: &impl CheckpointChain,
    proved: &[Proved],
) -> anyhow::Result<StoredReport> {
    let at = chain.observe(View::Finalized, &[]).await?;
    at.validate(&[])?;
    let Some(latest) = at.state.checkpoint.as_ref().map(|(seq, _)| *seq) else { return Ok(StoredReport::default()) };
    let entries =
        super::pq::scan(path, |entry| {
            Ok(match entry {
                // A rebuilt link is a checkpoint the store may hold, at its own seq.
                LogEntry::Checkpoint(cp)
                | LogEntry::Link(crate::log::LinkEntry {
                    work: crate::checkpoints::Work { checkpoint: cp, .. }, ..
                }) if cp.v3.is_some() && cp.seq <= latest => Some(cp),
                _ => None,
            })
        })?;
    let checked: Vec<anyhow::Result<bool>> = stream::iter(&entries)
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
        .collect()
        .await;
    // The log may hold a link at a seq that holds another checkpoint too. That is a checkpoint an older release signed
    // past the cap, or a link the outgoing key logged and never posted that a promoted key rebuilt. The store's record
    // at the seq is to match one of them. Every other there must sign the same root and prefix, as one history does.
    let mut by_seq: std::collections::BTreeMap<u64, Vec<(&Checkpoint, anyhow::Result<bool>)>> =
        std::collections::BTreeMap::new();
    for (cp, result) in entries.iter().zip(checked) {
        by_seq.entry(cp.seq).or_default().push((cp, result));
    }
    let mut posted = Vec::with_capacity(by_seq.len());
    for (seq, results) in by_seq {
        let Some((matched, held)) = results.iter().find_map(|(cp, result)| Some(*cp).zip(result.as_ref().ok())) else {
            let mut results = results.into_iter();
            return Err(results.find_map(|(_, result)| result.err()).expect("every result is an error"));
        };
        let history = |cp: &Checkpoint| (cp.root.clone(), cp.v3.as_ref().map(|v3| v3.prefix));
        ensure!(
            results.iter().all(|(cp, _)| history(cp) == history(matched)),
            "the log holds checkpoints at seq {seq} that sign another root or prefix than the one the store holds"
        );
        posted.push(*held);
    }
    let proved: Vec<bool> = stream::iter(proved.iter().filter(|proved| proved.seq <= latest))
        .map(|proved| {
            let at = &at;
            async move {
                let stored = chain.stored_checkpoint(at, proved.seq).await?;
                if stored.signer.is_zero() {
                    return anyhow::Ok(false);
                }
                check_proved(&stored, proved)?;
                Ok(true)
            }
        })
        .buffered(READS_IN_FLIGHT)
        .try_collect()
        .await?;
    let checked = posted.len() + proved.len();
    let matched = posted.iter().chain(&proved).filter(|posted| **posted).count();
    Ok(StoredReport { matched, unposted: checked - matched })
}

/// Checks the store's record `stored` of a checkpoint the log lacks against the root, cumulative command prefix, inputs
/// digest and stamp the replay `proved` there.
/// Error cases:
/// - a field differs, naming it and both values
fn check_proved(stored: &StoredCheckpoint, proved: &Proved) -> anyhow::Result<()> {
    let seq = proved.seq;
    let fields = [
        ("root", proved.root, B256::from(stored.root.0)),
        ("prefix", proved.prefix, B256::from(stored.prefix.0)),
        ("inputs", proved.inputs, B256::from(stored.inputs.0)),
    ];
    for (field, replayed, vault) in fields {
        ensure!(
            replayed == vault,
            "the checkpoint the log lacks at seq {seq}, which a gap's edge proved, has {field} {vault} in the vault, \
             and the replay's is {replayed}"
        );
    }
    ensure!(
        proved.stamp == stored.stamp,
        "the checkpoint the log lacks at seq {seq}, which a gap's edge proved, has stamp {} in the vault, and its \
         command's is {}",
        stored.stamp,
        proved.stamp
    );
    Ok(())
}
