//! The gaps `engine watch`'s copy holds: spans of its log it took from ranges published on chain, where neither the
//! operator's stream nor its archive served them, each the range's commands and none of the log's other entries. They
//! are kept in `<data_dir>/gaps.json` beside the copy, written whole before the copy takes a range, which a start reads
//! before it builds the copy's replica (`Follower::open_with_gaps`), so the replay takes them as gaps and names what
//! they leave unauthenticated.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::availability::published::Published;

/// A gap the copy holds: its seqs, and the posting and challenge whose published range filled it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Recorded {
    pub first_seq: u64,
    pub last_seq: u64,
    pub checkpoint_seq: u64,
    pub challenge: u64,
}

/// The gaps file and what it holds.
#[derive(Debug)]
pub(crate) struct GapLog {
    path: PathBuf,
    gaps: Vec<Recorded>,
}

impl GapLog {
    /// The gaps kept at `path`, none when it does not exist.
    /// Error cases:
    /// - the file cannot be read, or does not parse
    pub(crate) fn open(path: &Path) -> anyhow::Result<Self> {
        let gaps = match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        Ok(Self { path: path.to_path_buf(), gaps })
    }

    /// The gaps' seqs, first to last, through `last`, the copy's last command: a gap past it, which a crash between
    /// the file's write and the copy's left behind, the copy does not hold, and one that holds it ends there, as a
    /// crash during the copy's write left it.
    pub(crate) fn spans(&self, last: Option<u64>) -> Vec<(u64, u64)> {
        let Some(last) = last else { return Vec::new() };
        let held = self.gaps.iter().filter(|gap| gap.first_seq <= last);
        held.map(|gap| (gap.first_seq, gap.last_seq.min(last))).collect()
    }

    /// Forgets the gaps past `last`, the copy's last command, which a crash left recorded and untaken, and ends there one
    /// that holds it, which a crash cut short, so the stream may serve those seqs whole and a later fill records the rest
    /// as a gap of its own.
    /// Error cases:
    /// - the file cannot be written
    pub(crate) fn forget_after(&mut self, last: Option<u64>) -> anyhow::Result<()> {
        let held: Vec<Recorded> = self
            .gaps
            .iter()
            .filter(|gap| last.is_some_and(|last| gap.first_seq <= last))
            .map(|gap| Recorded { last_seq: gap.last_seq.min(last.unwrap_or(gap.last_seq)), ..gap.clone() })
            .collect();
        if held != self.gaps {
            self.write(held)?;
        }
        Ok(())
    }

    /// Records `range` as a gap, the file written whole and synced, with its directory, before the copy takes it.
    /// Error cases:
    /// - the file cannot be written
    pub(crate) fn record(&mut self, range: &Published) -> anyhow::Result<()> {
        let mut gaps = self.gaps.clone();
        gaps.push(Recorded {
            first_seq: range.first_seq,
            last_seq: range.last_seq(),
            checkpoint_seq: range.origin.seq,
            challenge: range.challenge,
        });
        self.write(gaps)
    }

    /// Writes `gaps` in place of the file's, whole: staged, synced, moved into place and the directory synced.
    /// Error cases:
    /// - the file cannot be written
    fn write(&mut self, gaps: Vec<Recorded>) -> anyhow::Result<()> {
        let staged = self.path.with_extension("staged");
        let bytes = serde_json::to_vec_pretty(&gaps).context("encoding the gaps")?;
        let mut file = std::fs::File::create(&staged).with_context(|| format!("creating {}", staged.display()))?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .with_context(|| format!("writing {}", staged.display()))?;
        std::fs::rename(&staged, &self.path).with_context(|| format!("moving {} into place", staged.display()))?;
        if let Some(dir) = self.path.parent() {
            std::fs::File::open(dir)
                .and_then(|dir| dir.sync_all())
                .with_context(|| format!("syncing {}", dir.display()))?;
        }
        self.gaps = gaps;
        Ok(())
    }
}
