//! What the quote check keeps between runs in `quotes.json`: the quotes the watcher's record found outside their
//! tolerance and has not yet settled, each with what has become of it (whether it is paged, the checkpoint that covers
//! it, its challenge, when its published history was last asked for), the checkpoints the watcher's judge agreed that a
//! quote may still be challenged in, and each source it does not record that a logged quote named lately, so a restart
//! challenges no quote again, raises again what an earlier run left open and resolves what it no longer finds. A
//! restart still reads the copy's command at a quote's seq again before it pages or challenges the quote.

use std::path::{Path, PathBuf};

use anyhow::Context;
use engine_core::types::{MarketId, Millis};
use serde::{Deserialize, Serialize};

use crate::watch::quotes::check::Suspect;
use crate::watch::quotes::checker::Agreed;

const FILE: &str = "quotes.json";

/// What is kept.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Kept {
    pub suspects: Vec<Suspect>,
    #[serde(default)]
    pub unrecorded: Vec<Unrecorded>,
    #[serde(default)]
    pub agreed: Vec<Agreed>,
}

/// A source the watcher does not record that a logged quote of a market named, and when it last did, by the watcher's
/// clock: `watch_source_unchecked` is open for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Unrecorded {
    pub market: MarketId,
    pub source: String,
    pub last_ms: Millis,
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
        let temporary = self.0.with_extension("json.tmp");
        let mut file =
            std::fs::File::create(&temporary).with_context(|| format!("creating {}", temporary.display()))?;
        std::io::Write::write_all(&mut file, &serde_json::to_vec(kept)?).context("writing the kept quotes")?;
        file.sync_all().context("syncing the kept quotes")?;
        std::fs::rename(&temporary, &self.0).with_context(|| format!("replacing {}", self.0.display()))?;
        if let Some(dir) = self.0.parent() {
            std::fs::File::open(dir).and_then(|dir| dir.sync_all()).context("syncing the data directory")?;
        }
        Ok(())
    }
}
