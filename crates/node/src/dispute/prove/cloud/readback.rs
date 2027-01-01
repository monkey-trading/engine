//! This module reads a proof's parts back from the bucket into the side's work directory.

use std::path::Path;

use anyhow::{Context, ensure};

use crate::dispute::prove::cloud::api::{Api, MAX_OBJECT, TooLarge};
use crate::dispute::prove::cloud::{Cloud, retried};
use crate::dispute::prove::parts::Proof;

/// A proof's parts that are missing from the bucket, or do not read as a proof. The side proves such a step again,
/// whereas a failed read of the bucket is tried again later.
#[derive(Debug)]
pub(super) struct Missing(String);

impl std::fmt::Display for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Missing {}

impl Cloud {
    /// Downloads the proof's parts under the instance's own prefix `own` into the step's directory `dir`, and reads
    /// them. The parts go into a directory beside the parts' own, which replaces it only once every part is written.
    /// Each download is tried up to `ATTEMPTS` times.
    /// Error cases:
    /// - a part is missing or larger than its download's limit, or the parts do not read, as `Missing`
    /// - a download fails, or a file cannot be written
    pub(super) async fn read_back(&self, api: &Api, own: &str, dir: &Path) -> anyhow::Result<Proof> {
        let (parts, staged) = (dir.join("parts"), dir.join("parts.partial"));
        let _ = tokio::fs::remove_dir_all(&staged).await;
        tokio::fs::create_dir_all(&staged).await.with_context(|| format!("creating {}", staged.display()))?;
        let meta_object = format!("{own}/parts/meta.json");
        let meta = retried(|| api.download(&meta_object, 64 * 1024)).await.map_err(unreadable)?;
        let meta = meta.ok_or_else(|| Missing(format!("no object {meta_object}")))?;
        tokio::fs::write(staged.join("meta.json"), &meta).await?;
        let names: PartNames =
            serde_json::from_slice(&meta).map_err(|_| Missing("the parts' meta.json does not decode".to_owned()))?;
        for file in names.files().map_err(|e| Missing(format!("{e:#}")))? {
            let object = format!("{own}/parts/{file}");
            let bytes = retried(|| api.download(&object, MAX_OBJECT)).await.map_err(unreadable)?;
            let bytes = bytes.ok_or_else(|| Missing(format!("no object {object}")))?;
            tokio::fs::write(staged.join(&file), bytes).await?;
        }
        let _ = tokio::fs::remove_dir_all(&parts).await;
        tokio::fs::rename(&staged, &parts).await.with_context(|| format!("moving {}", staged.display()))?;
        Ok(read_parts(&parts).await.map_err(|e| Missing(format!("the parts do not read: {e:#}")))?)
    }
}

/// Returns `e` as `Missing` when it is an object over its download's limit, which no read can make readable, and as it
/// is otherwise.
fn unreadable(e: anyhow::Error) -> anyhow::Error {
    match e.is::<TooLarge>() {
        true => Missing(format!("{e:#}")).into(),
        false => e,
    }
}

/// The counts in the parts' `meta.json` that name the part files.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartNames {
    gkr_parts: usize,
    query_positions: Vec<serde_json::Value>,
}

impl PartNames {
    /// Returns the names of the part files, as `Proof::read` reads them.
    /// Error cases:
    /// - more parts than `Proof::read` takes
    fn files(&self) -> anyhow::Result<Vec<String>> {
        ensure!(self.gkr_parts <= 256 && self.query_positions.len() <= 256, "more parts than a proof holds");
        let mut files = vec!["header.bin".to_owned()];
        files.extend((0..self.gkr_parts).map(|i| format!("gkr-{i}.bin")));
        files.extend(["zerocheck.bin", "jagged.bin", "basefold.bin"].map(str::to_owned));
        files.extend((0..self.query_positions.len()).map(|g| format!("queries-{g}.bin")));
        Ok(files)
    }
}

/// Reads the proof whose parts are in `dir`, on a blocking thread.
/// Error cases:
/// - as `Proof::read`
pub(super) async fn read_parts(dir: &Path) -> anyhow::Result<Proof> {
    let dir = dir.to_owned();
    tokio::task::spawn_blocking(move || Proof::read(&dir)).await.context("reading the proof's parts")?
}
