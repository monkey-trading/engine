//! A watcher that starts when no operator serves its log reads it from the archive's bucket alone: the bucket's
//! ranges and the tail of a checkpoint the vault accepted, through the newest such checkpoint the bucket holds
//! (`archive::read_through`), written into the copy as a node's log is, for the replay to check as it checks any copy.

use std::io::{BufRead, BufReader};
use std::path::Path;

use anyhow::Context;
use engine_core::eip712::B256;
use tracing::warn;

use crate::archive::{Bucket, read_through};
use crate::log::{LogEntry, Manifest, SegmentedLog};
use crate::standby::archive::ArchiveClient;

/// Writes into the directory `dir` the log in `bucket` through the newest of `posted`, the checkpoints the vault
/// accepted as `(seq, root)`, that the bucket holds; returns that checkpoint's seq. A checkpoint the bucket lacks, as
/// one posted over commands the operator never published is, is skipped for the one before it. What `dir` held, as
/// the segments a backfill that failed part way leaves unlisted, is set aside to `<dir>.partial` first.
/// Error cases:
/// - the bucket holds the log through none of them, or the copy cannot be set aside or written
pub(super) async fn fill(
    archive: &ArchiveClient,
    bucket: &Bucket,
    dir: &Path,
    posted: &[(u64, B256)],
    segment_commands: u64,
) -> anyhow::Result<u64> {
    let mut newest_first: Vec<(u64, B256)> = posted.to_vec();
    newest_first.sort_unstable_by(|a, b| b.cmp(a));
    newest_first.dedup();
    let staged = dir.with_extension("bucket");
    let mut last_error = None;
    for (seq, root) in newest_first {
        let file = std::fs::File::create(&staged).with_context(|| format!("creating {}", staged.display()))?;
        let mut out = std::io::BufWriter::new(file);
        match read_through(archive.public(), bucket, (seq, root), &mut out).await {
            Ok(()) => {
                std::io::Write::flush(&mut out).context("flushing the log read from the bucket")?;
                set_aside(dir)?;
                write(&staged, dir, segment_commands)?;
                std::fs::remove_file(&staged).ok();
                return Ok(seq);
            }
            Err(e) => {
                warn!(seq, "the archive's bucket does not hold the log through this checkpoint: {e:#}");
                last_error = Some(e);
            }
        }
    }
    std::fs::remove_file(&staged).ok();
    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("the vault has accepted no checkpoint to read the log through")))
}

/// Moves what `dir` holds to `<dir>.partial`, replacing an earlier one, so the bucket's log is written into an empty
/// directory: a log opened over another's unlisted segments refuses them, or appends after one of them.
/// Error cases:
/// - the directory cannot be read, or the earlier `<dir>.partial` removed, or `dir` moved
fn set_aside(dir: &Path) -> anyhow::Result<()> {
    let holds = match std::fs::read_dir(dir) {
        Ok(mut entries) => entries.next().is_some(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
    };
    if !holds {
        return Ok(());
    }
    let aside = dir.with_extension("partial");
    if aside.exists() {
        std::fs::remove_dir_all(&aside).with_context(|| format!("removing {}", aside.display()))?;
    }
    std::fs::rename(dir, &aside).with_context(|| format!("setting {} aside", dir.display()))?;
    warn!(aside = %aside.display(), "what a failed backfill left in the copy is set aside before the bucket's log is written");
    Ok(())
}

/// Appends the entries of the JSON lines file `staged` to the log in `dir`, and lists its last segment.
/// Error cases:
/// - a line is not a log entry, or the log cannot be written
fn write(staged: &Path, dir: &Path, segment_commands: u64) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let (manifest, _) = tokio::sync::watch::channel(Manifest::default());
    let mut writer = SegmentedLog::open(dir, |_| Ok(()))?.into_writer(segment_commands, manifest)?;
    let lines = BufReader::new(std::fs::File::open(staged).context("reading the staged log")?);
    for line in lines.lines() {
        let line = line.context("reading the staged log")?;
        if line.trim().is_empty() {
            continue;
        }
        let entry: LogEntry = serde_json::from_str(&line).context("a staged line is not a log entry")?;
        writer.append(&entry).context("appending to the copy")?;
    }
    writer.seal_open_segment().context("listing the copy's last segment")?;
    writer.sync().context("syncing the copy")
}
