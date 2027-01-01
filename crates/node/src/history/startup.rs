//! This module activates the authenticated index and the log's catalog at startup.
//!
//! A startup plan holds only data that was read without writing and then verified. Nothing is written until the
//! node's external preflight has ended.
//!
//! This module does not build the startup plan. `sequencer::snapshots::paired_recovery` builds it from data that it
//! reads without writing and verifies. `preflight` carries the plan until writes are allowed.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use tracing::warn;

use crate::authenticated::Store;
use crate::config::{HistorySection, SnapshotSection};
use crate::history::authenticated::{Head, Index};
use crate::history::derived::RowsStore;
use crate::history::rebuild::ReplayFingerprint;
use crate::history::runtime::{self, Replacement};
use crate::log::CheckpointDomain;
use crate::log::catalog::CatalogRoot;
use crate::log::catalog_access::{CatalogRead, StoreCatalogRead};
use crate::log::catalog_head::VerifiedCatalogHead;
use crate::log::catalog_head::{CatalogDomain, CatalogHeadAuthority};
use crate::log::catalog_owner::CatalogOwner;
use crate::sequencer::ReplayedLog;
use crate::snapshot::generations::Allocate;
use crate::snapshot::head::StoreId;
use crate::snapshot::lifecycle::Lifecycle;
use crate::snapshot::{Prune, catalog_heads, pins::Pins};
use crate::tee::EnclaveKey;

pub(crate) struct Plan {
    pub snapshots: SnapshotSection,
    pub history: HistorySection,
    pub log_dir: PathBuf,
    pub domain: CheckpointDomain,
    pub source: Source,
    pub catalog: Catalog,
    /// The directory of the node's daily snapshots. A rebuild derives from them the rows that the history's store
    /// lacks.
    pub daily: Option<PathBuf>,
}

pub(crate) enum Source {
    Complete { id: StoreId, store: Store, head: Head },
    Rebuild { prefix: ReplayFingerprint },
}

pub(crate) enum Catalog {
    Complete { id: StoreId, store: Store, resume: Resume },
    Rebuild,
}

/// Where a complete catalog generation resumes writing.
pub(crate) enum Resume {
    /// The newest signed head. The replayed log holds everything that the head covers.
    Tip(Box<VerifiedCatalogHead>),
    /// The paired cache's own boundary. It is used in two cases:
    ///
    /// - no head verifies;
    /// - the log lost a tail that a head covered.
    Boundary(CatalogRoot),
}

impl Plan {
    /// Activates the plan on the replayed `log`, and returns the log and the history. Derived data is written only
    /// after the caller completes the on-chain checkpoint preflight and every other separate check that can reject
    /// the start.
    /// Error cases:
    /// - the snapshot lifecycle cannot be set up after the preflight (`Lifecycle::after_preflight`)
    /// - a publication of the lifecycle cannot be opened
    /// - for a catalog that resumes at its boundary, the catalog heads past that boundary cannot be listed
    /// - for a catalog that resumes at its boundary, a catalog head past that boundary cannot be removed
    /// - for a rebuild, a fresh pair of generations cannot be allocated
    /// - for a rebuild, the allocation gives no pair of generations
    /// - for a complete history generation, its pins cannot be refreshed
    /// - for a complete history generation, writes cannot be enabled
    /// - for a complete history generation, its versions after the newest signed head cannot be discarded
    /// - for a complete history generation, its index cannot resume at the newest signed head
    /// - for a rebuild, the allocation lacks a history generation
    /// - for a rebuild, the empty index cannot be created
    /// - the history's retention is invalid
    /// - the rebuild from the log fails (`sequencer::history_rebuild::rebuild_history_view`)
    /// - the rebuilt index's last command is not the replayed log's (`ReplayedLog::verify_history_tip`)
    /// - the rebuilt index's timestamp is not the replayed log's
    /// - the rebuilt index's command prefix is not the replayed log's
    /// - for a fresh catalog, the allocation lacks a catalog generation
    /// - the active catalog cannot be recorded
    /// - the catalog's head publication cannot be set up
    /// - the catalog's head authority cannot be set up
    /// - the catalog's store cannot enable writes
    /// - the catalog's store cannot discard its versions after the point it resumes from
    /// - the catalog owner cannot resume at the newest signed head
    /// - the catalog owner cannot resume at the catalog's boundary
    /// - a fresh catalog owner cannot be created
    /// - the replayed log rejects the catalog owner, for example when the log was opened from a follower's replica
    /// - the current generation's pins cannot be refreshed
    /// - the history owner cannot start (`runtime::Runtime::new`)
    pub(crate) fn activate(self, mut log: ReplayedLog, key: Arc<EnclaveKey>) -> Result<(ReplayedLog, super::History)> {
        let mut producer = self.snapshots.clone();
        let current_signer = key.pair();
        if !producer.trusted_signers.contains(&current_signer) {
            producer.trusted_signers.push(current_signer);
        }
        // A running, attested owner can protect its own writes, so its own signer is trusted. A restart still uses
        // the signers that the original config pins.
        let mut owners = Vec::new();
        if let Source::Complete { id, store, .. } = &self.source {
            owners.push((*id, store.clone()));
        }
        if let Catalog::Complete { id, store, .. } = &self.catalog {
            owners.push((*id, store.clone()));
        }
        let active_catalog = match &self.catalog {
            Catalog::Complete { id, .. } => Some(*id),
            Catalog::Rebuild => None,
        };
        let lifecycle = Lifecycle::after_preflight(producer.clone(), self.domain, owners, active_catalog)?;
        if let Err(error) = crate::snapshot::reclaim(&producer, &mut lifecycle.publication()?) {
            warn!(
                alert = "snapshot_cleanup_failed",
                "interrupted cache publications remain until the next write: {error:#}"
            );
        }
        if let Catalog::Complete { id, resume: Resume::Boundary(boundary), .. } = &self.catalog {
            // Heads past the boundary refer to versions that the catalog discards below. The heads are removed
            // oldest first, and before history discards anything. After a crash part way through, the next start
            // therefore still sees the lost tail, in the newest remaining head or in history's heads.
            let mut publication = lifecycle.publication()?;
            for path in catalog_heads::after(&producer, *id, boundary.root.version)? {
                publication.remove(&path)?;
            }
        }
        let mut allocated = if matches!(self.source, Source::Rebuild { .. }) {
            Some(
                lifecycle
                    .allocate(Allocate::Pair)?
                    .context("history generation allocation waits for actual old readers")?,
            )
        } else {
            None
        };
        let current = match self.source {
            Source::Complete { id, store, head } => {
                let mut pins = Pins::new(id, store.clone(), lifecycle.payloads());
                pins.refresh(&producer, self.domain)?;
                store.enable_writes()?;
                // Versions committed after the newest signed head were never acknowledged.
                store.discard_after(&head.root)?;
                Replacement { id, index: Index::resume(store.clone(), head)?, store }
            }
            Source::Rebuild { prefix } => {
                let generation = allocated
                    .as_mut()
                    .and_then(|pair| pair.history.take())
                    .context("fresh history generation missing")?;
                let mut index = Index::empty(
                    generation.store.clone(),
                    generation.id.history_namespace(),
                    self.history.retention_ms()?,
                )?;
                let rows =
                    RowsStore::new(&self.history.dir, self.history.retention_ms()?).with_snapshots(self.daily.clone());
                crate::sequencer::history_rebuild::rebuild_history_view(
                    &self.log_dir,
                    log.manifest_view(),
                    &prefix,
                    &rows,
                    &mut index,
                )?;
                log.verify_history_tip(&index.head())?;
                Replacement { id: generation.id, store: generation.store, index }
            }
        };
        let (catalog_id, catalog_store, resume) = match self.catalog {
            Catalog::Complete { id, store, resume } => (id, store, Some(resume)),
            Catalog::Rebuild => {
                let generation = allocated
                    .as_mut()
                    .and_then(|pair| pair.catalog.take())
                    .context("fresh catalog generation missing")?;
                (generation.id, generation.store, None)
            }
        };
        lifecycle.active_catalog(catalog_id)?;
        let catalog_domain = CatalogDomain {
            chain_id: self.domain.chain_id,
            vault: self.domain.vault.0,
            log_id: catalog_id.catalog_namespace(),
        };
        let publication = catalog_heads::Publication::new(
            producer.clone(),
            catalog_id,
            catalog_domain.clone(),
            catalog_store.clone(),
            lifecycle.clone(),
        )?;
        let trust = catalog_heads::trust(&producer, catalog_domain);
        let authority = CatalogHeadAuthority::new(trust, key.clone(), publication)?;
        let probe = catalog_store.clone();
        let read: Arc<dyn CatalogRead> = Arc::new(StoreCatalogRead::new(
            Arc::new(catalog_store.clone()),
            Arc::new(move |root| probe.ensure_current(root)),
        ));
        catalog_store.enable_writes()?;
        let owner = match resume {
            Some(Resume::Tip(tip)) => {
                // Versions committed after the newest signed tip were never acknowledged.
                catalog_store.discard_after(&tip.catalog().root)?;
                CatalogOwner::resume(Arc::new(catalog_store), read, *tip, authority)?
            }
            Some(Resume::Boundary(boundary)) => {
                // The later versions hold what the log lost, or no head refers to them.
                catalog_store.discard_after(&boundary.root)?;
                CatalogOwner::resume_at_boundary(Arc::new(catalog_store), read, boundary, authority)?
            }
            None => CatalogOwner::create(
                Arc::new(catalog_store),
                read,
                crate::authenticated::Root::empty(catalog_id.catalog_namespace()),
                authority,
            )?,
        };
        log = if active_catalog.is_some() { log.bind_catalog(owner)? } else { log.attach_catalog(owner)? };
        let mut pins = Pins::new(current.id, current.store.clone(), lifecycle.payloads());
        pins.refresh(&producer, self.domain)?;
        let log_dir = self.log_dir;
        let domain = self.domain;
        let repair_lifecycle = lifecycle.clone();
        let rows = RowsStore::new(&self.history.dir, self.history.retention_ms()?).with_snapshots(self.daily);
        let rebuild: runtime::Rebuild = Box::new(move |expected, stopped| {
            rebuild_generation(&repair_lifecycle, &log_dir, &rows, expected, stopped)
        });
        let config = runtime::Config { snapshots: producer, domain, key, lifecycle, catalog_store: catalog_id };
        let runtime = runtime::Runtime::new(current, pins, config, rebuild)?;
        Ok((log, super::History::authenticated(runtime)))
    }
}

/// Builds a fresh generation from the log to replace a damaged one, and returns it. The allocation waits only for
/// the lifetimes of real readers. Cancelling the rebuild never drops the readers' pins or discards evidence.
/// Error cases:
/// - the allocation fails
/// - the allocation lacks a history generation
/// - the empty index cannot be created
/// - `expected` has a last command but no timestamp
/// - the strict rebuild from the log fails
/// - the rebuild is cancelled
/// - the rebuilt state differs from `expected`
fn rebuild_generation(
    lifecycle: &Lifecycle,
    log_dir: &std::path::Path,
    rows: &RowsStore,
    expected: &Head,
    stopped: &AtomicBool,
) -> Result<Replacement> {
    let mut pair = loop {
        ensure!(!stopped.load(Ordering::Acquire), "history repair cancelled");
        if let Some(pair) = lifecycle.allocate(Allocate::History)? {
            break pair;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let generation = pair.history.take().context("replacement history generation missing")?;
    let mut index = Index::empty(generation.store.clone(), generation.id.history_namespace(), expected.retention_ms)?;
    if let Some(seq) = expected.last_seq() {
        crate::sequencer::history_rebuild::rebuild_history_prefix(
            log_dir,
            (seq, expected.last_ts().context("complete repair head lacks time")?, expected.command_prefix),
            rows,
            &mut index,
            stopped,
        )?;
    }
    let mut comparable = expected.clone();
    comparable.root = index.head().root;
    ensure!(comparable == index.head(), "fresh history generation differs from the complete source prefix");
    Ok(Replacement { id: generation.id, store: generation.store, index })
}
