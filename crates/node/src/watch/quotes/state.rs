//! This module saves and loads what the quote check stores between runs, in `quotes.json`.
//!
//! The file holds two things:
//!
//! - The quotes that the watcher's record found outside their tolerance and that have not settled. Each stores what
//!   has happened to it (`check::Progress`), such as whether it is paged, the checkpoint that covers it, its challenge,
//!   and when its published history was last asked for.
//! - Each source that the watcher does not record and that a logged quote named lately. The quotes counted under
//!   `other` are stored with them (`unchecked`).
//!
//! A restart therefore challenges no quote again. It raises again what an earlier run left open, and resolves what it
//! does not find. A restart still reads the copy's command at a quote's seq again before it pages or challenges the
//! quote. The checker writes the file only when what it stores has changed.
//!
//! The checkpoints that the judge found are stored apart, in `judged.json` (`judged`).

use std::path::{Path, PathBuf};

use anyhow::Context;
use engine_core::types::{MarketId, Millis};
use serde::{Deserialize, Serialize};

use crate::watch::quotes::check::Suspect;

const FILE: &str = "quotes.json";

/// What `quotes.json` stores.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Kept {
    pub suspects: Vec<Suspect>,
    #[serde(default)]
    pub unrecorded: Vec<Unrecorded>,
    /// The quotes that the watcher cannot check, counted under `other`. It records when such a logged quote last came,
    /// and when their warning resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unrecorded_other: Option<Unchecked>,
}

/// A source that the watcher does not record and that a logged quote of a market named, with when it last did, by the
/// watcher's clock. `watch_source_unchecked` is open for the source until it resolves. The source is stored for a day
/// after that, so the first poll after a start logs its resolution again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Unrecorded {
    pub market: MarketId,
    pub source: String,
    pub last_ms: Millis,
    /// When the source's warning resolved, by the watcher's clock. It is `None` while the warning stands.
    #[serde(default)]
    pub resolved_ms: Option<Millis>,
}

/// When a logged quote that the watcher cannot check last came, by the watcher's clock, and when its warning resolved.
/// `resolved_ms` is `None` while the warning stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Unchecked {
    pub last_ms: Millis,
    #[serde(default)]
    pub resolved_ms: Option<Millis>,
}

/// The path of `quotes.json` in the data directory.
pub(crate) struct KeptFile(PathBuf);

impl KeptFile {
    /// Returns the file in the data directory `dir`.
    pub(crate) fn in_dir(dir: &Path) -> Self {
        Self(dir.join(FILE))
    }

    /// Returns what the file stores, or an empty store when the file does not exist.
    /// Error cases:
    /// - The file cannot be read or does not parse.
    pub(crate) fn load(&self) -> anyhow::Result<Kept> {
        match std::fs::read(&self.0) {
            Ok(bytes) => serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", self.0.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Kept::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", self.0.display())),
        }
    }

    /// Saves `kept`, whole or not at all.
    /// Error cases:
    /// - The file cannot be written or renamed into place.
    pub(crate) fn save(&self, kept: &Kept) -> anyhow::Result<()> {
        write_whole(&self.0, &serde_json::to_vec(kept)?)
    }
}

/// Writes `bytes` to `path`, whole or not at all. Writes through a file beside it, which is synced and renamed into
/// place. Then syncs the directory.
/// Error cases:
/// - The file cannot be written, synced or renamed into place.
/// - The directory cannot be synced.
pub(crate) fn write_whole(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let temporary = path.with_extension("json.tmp");
    let mut file = std::fs::File::create(&temporary).with_context(|| format!("creating {}", temporary.display()))?;
    std::io::Write::write_all(&mut file, bytes).with_context(|| format!("writing {}", temporary.display()))?;
    file.sync_all().with_context(|| format!("syncing {}", temporary.display()))?;
    std::fs::rename(&temporary, path).with_context(|| format!("replacing {}", path.display()))?;
    if let Some(dir) = path.parent() {
        std::fs::File::open(dir).and_then(|dir| dir.sync_all()).context("syncing the data directory")?;
    }
    Ok(())
}
