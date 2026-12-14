//! The signed log heads the operator's stream carried, kept as the watcher saw them: a proof that two signed
//! artefacts conflict needs both. One line of JSON each, appended and synced; a head already in the file's last
//! lines, whole, is not written again, and two heads that differ in any field are both kept.

use std::collections::{BTreeSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;

use anyhow::Context;

use crate::log_heads::SignedHead;

const FILE: &str = "heads.jsonl";
/// How many of the latest lines are remembered to keep a head from being written twice.
const REMEMBERED: usize = 4096;

/// The heads file.
pub(super) struct Heads {
    file: File,
    /// The latest lines written or found, oldest first, and the same as a set.
    recent: VecDeque<String>,
    seen: BTreeSet<String>,
}

impl Heads {
    /// Opens the heads file in `dir`, appending to what it holds.
    /// Error cases:
    /// - the directory or file cannot be created, read or opened
    pub(super) fn open(dir: &Path) -> anyhow::Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let path = dir.join(FILE);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let skip = text.lines().count().saturating_sub(REMEMBERED);
        let recent: VecDeque<String> = text.lines().skip(skip).map(str::to_owned).collect();
        let seen = recent.iter().cloned().collect();
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        Ok(Self { file, recent, seen })
    }

    /// Writes `head` unless the same head, whole, is among the latest lines; whether it did.
    /// Error cases:
    /// - the line cannot be written or synced
    pub(super) fn keep(&mut self, head: &SignedHead) -> anyhow::Result<bool> {
        let line = serde_json::to_string(head).context("encoding a signed head")?;
        if !self.seen.insert(line.clone()) {
            return Ok(false);
        }
        self.recent.push_back(line.clone());
        if self.recent.len() > REMEMBERED
            && let Some(oldest) = self.recent.pop_front()
        {
            self.seen.remove(&oldest);
        }
        self.file
            .write_all(line.as_bytes())
            .and_then(|()| self.file.write_all(b"\n"))
            .context("writing a signed head")?;
        self.file.sync_data().context("syncing the heads file")?;
        Ok(true)
    }
}
