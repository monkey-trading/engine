//! The watcher's progress, kept between runs: how far the vault's checkpoints were all accounted for (matched, or
//! paged for), and the postings it paged for, which a restart judges again whether or not its walk passes their
//! blocks. Nothing in it is trusted: the copy replays on start, and each posting is judged against the replay again.

use std::path::{Path, PathBuf};

use alloy::primitives::B256;
use anyhow::Context;
use serde::{Deserialize, Serialize};

const FILE: &str = "state.json";

/// What is kept.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct State {
    pub chain_id: u64,
    pub vault: String,
    /// Every `CheckpointPosted` event in blocks through this one matched the copy's replay, or is in `open`.
    pub settled_through: u64,
    /// The postings that differed from the replay or named commands the copy could not get, which the walk went
    /// past; they are judged at every poll until the chain stops showing them.
    #[serde(default)]
    pub open: Vec<(u64, B256)>,
}

/// The state file in the data directory.
pub(super) struct StateFile(PathBuf);

impl StateFile {
    /// The state file of the data directory `dir`.
    pub(super) fn in_dir(dir: &Path) -> Self {
        Self(dir.join(FILE))
    }

    /// What was kept, if anything.
    /// Error cases:
    /// - the file cannot be read or does not parse
    pub(super) fn load(&self) -> anyhow::Result<Option<State>> {
        match std::fs::read(&self.0) {
            Ok(bytes) => {
                Ok(Some(serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", self.0.display()))?))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", self.0.display())),
        }
    }

    /// Keeps `state`, whole or not at all.
    /// Error cases:
    /// - the file cannot be written or renamed into place
    pub(super) fn save(&self, state: &State) -> anyhow::Result<()> {
        let temporary = self.0.with_extension("json.tmp");
        let mut file =
            std::fs::File::create(&temporary).with_context(|| format!("creating {}", temporary.display()))?;
        std::io::Write::write_all(&mut file, &serde_json::to_vec(state)?).context("writing the progress")?;
        file.sync_all().context("syncing the progress")?;
        std::fs::rename(&temporary, &self.0).with_context(|| format!("replacing {}", self.0.display()))?;
        if let Some(dir) = self.0.parent() {
            std::fs::File::open(dir).and_then(|dir| dir.sync_all()).context("syncing the data directory")?;
        }
        Ok(())
    }
}
