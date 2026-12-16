//! The watcher's reads of the archive's bucket alone, when no operator serves its log: the bucket's ranges and the tail
//! of a checkpoint the vault accepted, through the newest such checkpoint the bucket holds (`archive::read_through`).
//! A watcher that starts with nothing writes them into the copy as a node's log is, for the replay to check as it
//! checks any copy; one whose copy trails takes the entries past its head as a tail (`take_through`).

use std::io::{BufRead, BufReader};
use std::path::Path;

use anyhow::Context;
use engine_core::eip712::B256;
use tracing::warn;

use crate::archive::{Bucket, read_through, read_through_from};
use crate::log::{LogEntry, Manifest, Offset, SegmentedLog, offset_of};
use crate::standby::Follower;
use crate::standby::archive::ArchiveClient;

/// How many bytes of entries a catch-up hands the copy at a time: a few MiB, and a few KiB in tests, so a test's take
/// spans several.
pub(super) const TAKE_BYTES: usize = if cfg!(test) { 4 << 10 } else { 4 << 20 };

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

/// Hands the copy the entries after its head as the bucket's read writes them.
struct Taker<'a> {
    follower: &'a mut Follower,
    /// The copy's head, and the offset of the last entry read.
    head: Offset,
    previous: Option<Offset>,
    /// The partial last line, and the whole lines after the head not yet taken, which the copy takes once they come to
    /// `batch` bytes.
    line: Vec<u8>,
    pending: Vec<u8>,
    batch: usize,
    taken: u64,
    /// What failed in a write, whole: the read that wrote it keeps only its text.
    failure: Option<anyhow::Error>,
}

impl Taker<'_> {
    /// Takes the pending lines into the copy, the replay off the runtime's other tasks where it can be.
    /// Error cases:
    /// - the copy refuses an entry (see `Follower::take_tail`)
    fn take(&mut self) -> anyhow::Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let (follower, head, pending) = (&mut *self.follower, self.head, &self.pending);
        let taken = blocking(|| follower.take_tail(head, pending))?;
        self.taken += taken;
        self.head = self.follower.head().context("the copy's head after a take")?;
        self.pending.clear();
        Ok(())
    }

    /// Reads one whole line, keeping it when its entry is after the head.
    /// Error cases:
    /// - the line is not a log entry, or does not follow the one before it
    fn line(&mut self, line: &[u8]) -> anyhow::Result<()> {
        if line.trim_ascii().is_empty() {
            return Ok(());
        }
        let entry: LogEntry = serde_json::from_slice(line).context("a line the bucket served is not a log entry")?;
        let at = offset_of(self.previous, &entry)?;
        self.previous = Some(at);
        if at > self.head {
            self.pending.extend_from_slice(line);
            self.pending.push(b'\n');
        }
        Ok(())
    }

    /// Reads the whole lines `bytes` completes, keeping a partial last one for the next write, and takes the pending
    /// lines each time they come to a batch.
    /// Error cases:
    /// - as `line` and `take`
    fn lines(&mut self, bytes: &[u8]) -> anyhow::Result<()> {
        for piece in bytes.split_inclusive(|byte| *byte == b'\n') {
            if piece.last() != Some(&b'\n') {
                self.line.extend_from_slice(piece);
                continue;
            }
            let whole = if self.line.is_empty() {
                piece[..piece.len() - 1].to_vec()
            } else {
                let mut joined = std::mem::take(&mut self.line);
                joined.extend_from_slice(&piece[..piece.len() - 1]);
                joined
            };
            self.line(&whole)?;
            if self.pending.len() >= self.batch {
                self.take()?;
            }
        }
        Ok(())
    }
}

impl std::io::Write for Taker<'_> {
    /// `lines`, its failure kept whole (`failure`) for `take_through` to return.
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.lines(bytes).map(|()| bytes.len()).map_err(|e| {
            let text = std::io::Error::other(format!("{e:#}"));
            self.failure = Some(e);
            text
        })
    }

    /// Nothing is buffered past what `write` handles.
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Runs `work` in `block_in_place` on a multi-threaded runtime, so a long replay leaves the runtime's other tasks
/// running, and in place elsewhere.
fn blocking<T>(work: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current().map(|handle| handle.runtime_flavor()) {
        Ok(tokio::runtime::RuntimeFlavor::MultiThread) => tokio::task::block_in_place(work),
        _ => work(),
    }
}

/// Takes into `follower`'s copy, as a tail (`Follower::take_tail`), the entries after its head of the log in `bucket`
/// through the vault's checkpoint `(seq, root)`, read from the range holding the copy's head on, `batch` bytes of
/// entries at a time (`TAKE_BYTES`); returns how many entries the copy took.
/// Error cases:
/// - the copy holds no entry, the bucket holds the log through none of the checkpoint, a line does not parse, or the
///   copy refuses an entry (`ReplicaRefused`, see `Follower::take_tail`), in whichever batch it is
pub(super) async fn take_through(
    archive: &ArchiveClient,
    bucket: &Bucket,
    (seq, root): (u64, B256),
    follower: &mut Follower,
    batch: usize,
) -> anyhow::Result<u64> {
    let head = follower.head().context("the copy holds no entry")?;
    let (line, pending) = (Vec::new(), Vec::new());
    let mut taker = Taker { follower, head, previous: None, line, pending, batch, taken: 0, failure: None };
    // From the head's own range: entries after the head at its seq may be in the range before the next seq's.
    if let Err(read) = read_through_from(archive.public(), bucket, (seq, root), head.seq, &mut taker).await {
        return Err(taker.failure.take().unwrap_or(read));
    }
    let last = std::mem::take(&mut taker.line);
    taker.line(&last)?;
    taker.take()?;
    Ok(taker.taken)
}
