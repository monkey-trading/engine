//! The quotes the watcher's record found outside their tolerance and has not yet settled, kept between runs in
//! `quotes.json`: a restart checks each on the published history again and challenges it, unless the chain shows it
//! challenged or decided already. Nothing in it is trusted: each is judged again before anything acts on it.

use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::{Deserialize, Serialize};

use super::check::Suspect;

const FILE: &str = "quotes.json";

/// What is kept.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Kept {
    pub suspects: Vec<Suspect>,
}

/// The file in the data directory.
pub(super) struct KeptFile(PathBuf);

impl KeptFile {
    /// The file of the data directory `dir`.
    pub(super) fn in_dir(dir: &Path) -> Self {
        Self(dir.join(FILE))
    }

    /// What was kept, or nothing.
    /// Error cases:
    /// - the file cannot be read or does not parse
    pub(super) fn load(&self) -> anyhow::Result<Kept> {
        match std::fs::read(&self.0) {
            Ok(bytes) => serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", self.0.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Kept::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", self.0.display())),
        }
    }

    /// Keeps `kept`, whole or not at all.
    /// Error cases:
    /// - the file cannot be written or renamed into place
    pub(super) fn save(&self, kept: &Kept) -> anyhow::Result<()> {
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
