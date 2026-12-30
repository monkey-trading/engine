//! This module opens the marks cache. `create` opens a fresh file and rejects a path that already holds a cache. The
//! test-only `open` discards a file that fails the schema check, and establishes the committed anchors of a reopened
//! file.
//!
//! This module does not import a previous run's rows. `import` does that.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use anyhow::{Context, bail, ensure};
use rand::RngCore;
use rand::rngs::OsRng;

use rusqlite::{Connection, TransactionBehavior};
#[cfg(test)]
use tracing::warn;

use engine_core::types::Millis;

use crate::history::marks::Retentions;
use crate::history::marks::store::auth::{Epoch, run_mac};
use crate::history::marks::store::{
    BUSY_TIMEOUT, Reader, SCHEMA, SCHEMA_VERSION, Store, expected_schema, reset, store,
};

impl Store {
    /// Opens the cache in `dir`, at `MARKS_FILE` beside the history index, and authenticates rows with `mac_key`. Only
    /// tests construct the cache this way. Startup seeds the hidden file and then activates it.
    /// Error cases:
    /// - as for `open` (see `open_checked`)
    #[cfg(test)]
    pub fn open_in(dir: &Path, retentions: Retentions, mac_key: [u8; 32]) -> anyhow::Result<Self> {
        Self::open(&dir.join(super::MARKS_FILE), retentions, mac_key)
    }

    /// Opens the cache at `path`, and creates its directory, the file and the schema if they are missing. A file that
    /// cannot be opened, holds another version of the schema, or holds a schema this code did not create, is
    /// discarded and rebuilt. The cache is derived, so nothing in it outranks a rebuild.
    /// Error cases:
    /// - the first open fails and no file existed, as for `open_checked`
    /// - the existing file cannot be discarded
    /// - a fresh file cannot be created in place of a discarded one
    #[cfg(test)]
    pub fn open(path: &Path, retentions: Retentions, mac_key: [u8; 32]) -> anyhow::Result<Self> {
        let found_file = path.exists();
        match Self::open_checked(path, retentions, mac_key, false) {
            Ok(store) => Ok(store),
            Err(e) if !found_file => Err(e),
            Err(e) => {
                warn!(alert = "marks_cache_discarded", path = %path.display(), "rebuilding the marks cache: {e:#}");
                store::discard(path)?;
                Self::open_checked(path, retentions, mac_key, false)
            }
        }
    }

    /// Creates the cache at `path`, which must hold no cache. The run nonce is drawn here, in the node, and the
    /// store's key is derived from that value, never from one the file carries. A file that the host left or planted
    /// at the path therefore cannot choose the key. Startup and a rebuild call this function after they discard what
    /// was there.
    /// Error cases:
    /// - the path already holds a cache or any schema
    /// - as for `open_checked`
    pub fn create(path: &Path, retentions: Retentions, mac_key: [u8; 32]) -> anyhow::Result<Self> {
        Self::open_checked(path, retentions, mac_key, true)
    }

    /// Opens the cache at `path`, and creates its directory, the file and the schema if they are missing. One
    /// transaction checks the schema and the integrity of the whole file.
    /// Error cases:
    /// - the directory or the file cannot be created or opened
    /// - the file is not a SQLite database
    /// - the file holds another version of the schema
    /// - the file cannot use a write-ahead log
    /// - the committed anchors cannot be read
    /// - the file holds a schema that this code did not create
    /// - SQLite's integrity check finds the file damaged
    /// - the file holds no run nonce
    /// - the file's run nonce has another length
    /// - `fresh` is set and the file already holds any schema
    fn open_checked(path: &Path, retentions: Retentions, mac_key: [u8; 32], fresh: bool) -> anyhow::Result<Self> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let mut conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        store::harden(&conn)?;
        conn.busy_timeout(BUSY_TIMEOUT).context("setting the busy timeout")?;
        let mode: String = conn
            .pragma_update_and_check(None, "journal_mode", "wal", |row| row.get(0))
            .with_context(|| format!("opening {}", path.display()))?;
        ensure!(mode == "wal", "{} cannot use a write-ahead log, only {mode}", path.display());
        conn.pragma_update(None, "synchronous", "normal").context("setting synchronous")?;
        let schema = expected_schema();
        let tx = conn.transaction().context("starting the schema check")?;
        match tx.pragma_query_value(None, "user_version", |row| row.get(0)).context("reading the schema version")? {
            0 => {
                tx.execute_batch(SCHEMA).context("creating the marks schema")?;
                let mut epoch = Epoch::default();
                OsRng.fill_bytes(&mut epoch);
                tx.execute("INSERT INTO epoch (id, nonce) VALUES (0, ?1)", [epoch]).context("drawing the run nonce")?;
                tx.pragma_update(None, "user_version", SCHEMA_VERSION).context("setting the schema version")?;
            }
            _ if fresh => bail!("{} already holds a cache and is not created over", path.display()),
            SCHEMA_VERSION => {}
            other => bail!("{} holds marks schema {other}, not {SCHEMA_VERSION}", path.display()),
        }
        store::check_schema(&tx, &schema, path)?;
        // A torn page, or an index that does not match its table, would fail a later write or serve another row.
        // One bad entry is enough to reject the file.
        let integrity: String =
            tx.query_row("PRAGMA integrity_check(1)", [], |row| row.get(0)).context("checking the marks cache")?;
        ensure!(integrity == "ok", "{} is damaged: {integrity}", path.display());
        let epoch = read_epoch(&tx)?;
        tx.commit().context("committing the marks schema")?;
        let mac = run_mac(&mac_key, &epoch);
        let store = Self {
            conn,
            path: path.to_owned(),
            retentions,
            mac,
            mac_key,
            newest_seen: Millis::MIN,
            schema,
            anchors: Arc::default(),
            ready: Arc::new(AtomicBool::new(true)),
        };
        // An existing file gets its anchors established here. Such a file is a reopened cache in tests, because
        // production opens a fresh seed. Re-derivation at recovery validates the anchors before any read.
        store.establish_anchors()?;
        Ok(store)
    }

    /// Returns a reader of this cache for the API, which uses its own read-only connections. The store goes on
    /// writing for the task that owns it. The reader shares the committed chain anchors, so every page it serves is
    /// checked against the index that this store advances.
    pub fn reader(&self) -> Reader {
        Reader::new(self.path.clone(), self.mac.clone(), self.anchors.clone(), self.ready.clone())
    }

    /// Returns this cache's retention policy, which is recorded when a backfill completes.
    pub fn retentions(&self) -> Retentions {
        self.retentions
    }

    /// Returns the path of the cache's file, which activation renames.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Points this store at its file's new path after activation renames the file into place. The open connection is
    /// unaffected, and readers built after this call follow the new path.
    pub fn relocate(&mut self, path: PathBuf) {
        self.path = path;
    }

    /// Validates every pair's chain on disk. Every row must authenticate, and every link must point to the row
    /// actually below it. Startup runs this check after importing a prior cache. A host-altered file is then rebuilt
    /// from nothing, and the log and a configured backfill re-derive it. The node therefore neither serves rejections
    /// nor stops on a later write.
    /// Error cases:
    /// - the check's transaction cannot start
    /// - the file holds a schema this code did not create
    /// - the snapshot query fails
    /// - a stored row does not decode
    /// - a stored resolution is out of range
    /// - a stored row fails authentication
    /// - a chain link does not resolve
    pub fn validate_chains(&mut self) -> anyhow::Result<()> {
        let tx =
            self.conn.transaction_with_behavior(TransactionBehavior::Immediate).context("starting a marks check")?;
        store::check_schema(&tx, &self.schema, &self.path)?;
        reset::validate_chains(&self.mac, &tx)
    }
}

/// Returns the run nonce of the file that `conn` holds.
/// Error cases:
/// - the query fails
/// - the file holds no run nonce
/// - the file's run nonce has another length
pub(super) fn read_epoch(conn: &Connection) -> anyhow::Result<Epoch> {
    conn.query_row("SELECT nonce FROM epoch WHERE id = 0", [], |row| row.get(0)).context("reading the run nonce")
}
