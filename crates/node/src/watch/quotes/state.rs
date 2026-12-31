//! What the quote check keeps between runs in `quotes.json`: the quotes the watcher's record found outside their
//! tolerance and has not yet settled, each with what has become of it (whether it is paged, the checkpoint that covers
//! it, its challenge, when its published history was last asked for), and each source it does not record that a logged
//! quote named lately, with the quotes counted under `other` (`unchecked`), so a restart challenges no quote again,
//! raises again what an earlier run left open and resolves what it no longer finds. A restart still reads the copy's
//! command at a quote's seq again before it pages or challenges the quote. The checkpoints the judge found are kept
//! apart, in `judged.json` (`judged`).

use std::path::{Path, PathBuf};

use anyhow::Context;
use engine_core::types::{MarketId, Millis};
use serde::{Deserialize, Serialize};

use crate::watch::quotes::check::Suspect;

const FILE: &str = "quotes.json";

/// What is kept.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Kept {
    pub suspects: Vec<Suspect>,
    #[serde(default)]
    pub unrecorded: Vec<Unrecorded>,
    /// The quotes the watcher cannot check counted under `other`, when a logged quote last was, and when their
    /// warning resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unrecorded_other: Option<Unchecked>,
}

/// A source the watcher does not record that a logged quote of a market named, and when it last did, by the watcher's
/// clock: `watch_source_unchecked` is open for it until it resolves, and the source is kept for a day after that, so
/// the first poll after a start logs its resolution again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Unrecorded {
    pub market: MarketId,
    pub source: String,
    pub last_ms: Millis,
    /// When its warning resolved, by the watcher's clock; none while it stands.
    #[serde(default)]
    pub resolved_ms: Option<Millis>,
}

/// When a logged quote the watcher cannot check last came, by the watcher's clock, and when the warning of it resolved,
/// none while it stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Unchecked {
    pub last_ms: Millis,
    #[serde(default)]
    pub resolved_ms: Option<Millis>,
}

/// The file in the data directory.
pub(crate) struct KeptFile(PathBuf);

impl KeptFile {
    /// The file of the data directory `dir`.
    pub(crate) fn in_dir(dir: &Path) -> Self {
        Self(dir.join(FILE))
    }

    /// What was kept, or nothing.
    /// Error cases:
    /// - the file cannot be read or does not parse
    pub(crate) fn load(&self) -> anyhow::Result<Kept> {
        match std::fs::read(&self.0) {
            Ok(bytes) => serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", self.0.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Kept::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", self.0.display())),
        }
    }

    /// Keeps `kept`, whole or not at all.
    /// Error cases:
    /// - the file cannot be written or renamed into place
    pub(crate) fn save(&self, kept: &Kept) -> anyhow::Result<()> {
        write_whole(&self.0, &serde_json::to_vec(kept)?)
    }
}

/// Writes `bytes` to `path`, whole or not at all: through a file beside it, synced and renamed into place, with the
/// directory synced after.
/// Error cases:
/// - the file cannot be written, synced or renamed into place, or the directory synced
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
