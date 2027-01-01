//! This module reads pages of account history from whichever index the node runs, and gives access to the
//! derived rows beside them.
//!
//! A page read from the authenticated index pins one complete version of the index until its blocking read ends.
//! The query is checked before the read, and a rejected query changes nothing. A proved read that then fails for a
//! reason that `transient` does not treat as transient invalidates the generation and asks the owner for a repair.
//!
//! This module does not change either index. `startup` prepares the authenticated index before the history owner
//! runs. The history owner in `runtime` then changes it, including the repair that this module asks for.
//! `store::Writer` writes the legacy index.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Context;
use rusqlite::ErrorCode;
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::task::spawn_blocking;

use crate::authenticated::{Lease, Store};
use crate::history::authenticated::{Head, Index};
use crate::history::binaries::BinaryTerms;
use crate::history::derived::{DerivedRows, RowsStore};
use crate::history::{Page, PageQuery, store};
use crate::snapshot::head::StoreId;

/// The most pages read at once, 16, each on a blocking thread. The value matches the legacy reader's limit for
/// the node.
const MAX_READS: usize = 16;

/// A reader of account history. It reads either the legacy SQL index or the latest complete version that the
/// authenticated owner published, which is immutable.
///
/// The reader also holds the newest commands' derived rows and the stored ones. The financing endpoint proves an
/// account's rows from them.
#[derive(Clone)]
pub struct Reader {
    backend: Backend,
    derived: watch::Receiver<DerivedRows>,
    stored: Option<Arc<RowsStore>>,
    terms: Option<Arc<BinaryTerms>>,
}

#[derive(Clone)]
enum Backend {
    Legacy(store::Reader),
    Authenticated(AuthenticatedReader),
}

#[derive(Clone)]
struct AuthenticatedReader {
    ready: watch::Receiver<bool>,
    published: watch::Receiver<Option<Arc<Published>>>,
    repair: mpsc::Sender<StoreId>,
    permits: Arc<Semaphore>,
}

/// Whether one generation of the authenticated index is still valid. A failed proof invalidates the generation,
/// including the heads published after the failed read began.
pub(super) struct Generation {
    pub store: StoreId,
    valid: AtomicBool,
}

/// One complete version of the authenticated index, as the owner published it. The owner publishes a version only
/// after a complete durable update or a completed verified repair.
pub(super) struct Published {
    pub store: Store,
    pub head: Head,
    pub generation: Arc<Generation>,
    _lease: Lease,
}

impl Generation {
    /// Returns a new generation in `store`, marked valid. This state is trusted, so it is never restored from
    /// metadata on the host.
    pub(super) fn new(store: StoreId) -> Arc<Self> {
        Arc::new(Self { store, valid: AtomicBool::new(true) })
    }

    /// Returns whether the generation is valid. It returns false once damage is detected. The owner then replaces the
    /// generation with verified rebuilt data.
    pub(super) fn valid(&self) -> bool {
        self.valid.load(Ordering::Acquire)
    }

    /// Marks the generation invalid, which requests a repair. It changes no protocol state, no root and no stored
    /// input.
    pub(super) fn invalidate(&self) {
        self.valid.store(false, Ordering::Release);
    }
}

impl Published {
    /// Returns the published version at `head`, after checking the index's fixed metadata there. A lease keeps that
    /// version alive for every reader that holds a clone of it.
    /// Error cases:
    /// - the metadata check fails
    /// - the root cannot be leased
    /// - the generation is invalid
    pub(super) fn new(store: Store, head: Head, generation: Arc<Generation>) -> anyhow::Result<Arc<Self>> {
        anyhow::ensure!(generation.valid(), "history generation requires repair");
        let lease = store.lease(&head.root)?;
        Index::resume(store.clone(), head.clone())?;
        Ok(Arc::new(Self { store, head, generation, _lease: lease }))
    }
}

impl Reader {
    /// Returns a reader of the legacy index at `path`, which serves pages once `ready` is set. The constructor
    /// preserves the legacy reader's public signature. It runs no integrity check. `store::Writer::open_with` and
    /// `HistoryPlan::for_member` run that check, as their documentation says.
    pub fn new(path: PathBuf, ready: watch::Receiver<bool>) -> Self {
        Self {
            backend: Backend::Legacy(store::Reader::new(path, ready)),
            derived: no_rows(),
            stored: None,
            terms: None,
        }
    }

    /// Returns a reader of the authenticated index. It reads the complete versions that the owner publishes, and
    /// sends repair requests to the owner's bounded queue.
    pub(super) fn authenticated(
        ready: watch::Receiver<bool>,
        published: watch::Receiver<Option<Arc<Published>>>,
        repair: mpsc::Sender<StoreId>,
    ) -> Self {
        Self {
            backend: Backend::Authenticated(AuthenticatedReader {
                ready,
                published,
                repair,
                permits: Arc::new(Semaphore::new(MAX_READS)),
            }),
            derived: no_rows(),
            stored: None,
            terms: None,
        }
    }

    /// Returns this reader with the derived rows that `derived` publishes and those that `stored` holds.
    pub(crate) fn with_derived(self, derived: watch::Receiver<DerivedRows>, stored: Option<Arc<RowsStore>>) -> Self {
        Self { derived, stored, ..self }
    }

    /// Returns this reader, which describes each binary row's strike from `terms`.
    pub(crate) fn with_terms(self, terms: Arc<BinaryTerms>) -> Self {
        Self { terms: Some(terms), ..self }
    }

    /// Returns the strikes' questions, when the node stores them.
    pub(crate) fn terms(&self) -> Option<&Arc<BinaryTerms>> {
        self.terms.as_ref()
    }

    /// Returns the newest commands' derived rows (`history::derived`).
    pub(crate) fn derived(&self) -> &watch::Receiver<DerivedRows> {
        &self.derived
    }

    /// Returns the derived rows that the history stored for its retention (`RowsStore`). Returns `None` when the node
    /// keeps no such store.
    pub(crate) fn stored(&self) -> Option<&Arc<RowsStore>> {
        self.stored.as_ref()
    }

    /// Returns the page that `query` asks for. Returns `None` while startup or a repair has not reached its
    /// required tip, which the API answers as `CatchingUp`.
    /// Error cases:
    /// - the legacy index's read fails (`store::Reader::page`)
    /// - the authenticated index's read fails (`AuthenticatedReader::page`)
    pub async fn page(&self, query: PageQuery) -> anyhow::Result<Option<Page>> {
        match &self.backend {
            Backend::Legacy(reader) => reader.page(query).await,
            Backend::Authenticated(reader) => reader.page(query).await,
        }
    }
}

impl AuthenticatedReader {
    /// Returns the page that `query` asks for, read on a blocking thread. The read holds both its admission permit
    /// and the lease on the immutable version until it ends.
    ///
    /// Readiness is checked first, and the query next. A rejected query changes nothing. A read that then fails for a
    /// reason that `transient` does not treat as transient invalidates the generation and requests a repair.
    ///
    /// Returns `None` in three cases:
    ///
    /// - the index is not ready, which is checked before the query;
    /// - no version is published;
    /// - the generation is invalid.
    ///
    /// Error cases:
    /// - the query is invalid
    /// - the read meets a failure that `transient` treats as transient, such as lock contention
    /// - the read fails for any other reason, such as data that cannot be proved or decoded
    /// - the blocking worker panics
    async fn page(&self, query: PageQuery) -> anyhow::Result<Option<Page>> {
        if !*self.ready.borrow() {
            return Ok(None);
        }
        query.validate()?;
        let Some(published) = self.published.borrow().clone() else {
            return Ok(None);
        };
        if !published.generation.valid() {
            return Ok(None);
        }
        let permit = self.permits.clone().acquire_owned().await.expect("the history read semaphore is never closed");
        if !published.generation.valid() {
            return Ok(None);
        }
        let repair = self.repair.clone();
        spawn_blocking(move || {
            let _permit = permit;
            let page =
                Index::resume(published.store.clone(), published.head.clone()).and_then(|index| index.page(query));
            if let Err(error) = &page
                && !transient(error)
            {
                published.generation.invalidate();
                // A full queue already wakes the owner. The owner always checks the current generation's validity, so
                // an older generation's queued signal cannot cause a newer repair request to be lost.
                let _ = repair.try_send(published.generation.store);
            }
            page.map(Some)
        })
        .await
        .context("authenticated history page worker")?
    }
}

/// Returns whether `error` is transient. A transient error does not show that data is corrupt. A rebuild would not
/// fix such an error either. A transient error therefore triggers no full verified rebuild. These errors are
/// transient:
///
/// - lock contention in SQLite;
/// - a file that SQLite cannot open;
/// - memory that SQLite, or the read of a returned value, cannot obtain.
pub(crate) fn transient(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<std::collections::TryReserveError>().is_some()
            || matches!(cause.downcast_ref::<rusqlite::Error>(), Some(rusqlite::Error::SqliteFailure(error, _))
            if matches!(
                error.code,
                ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked | ErrorCode::CannotOpen | ErrorCode::OutOfMemory
            ))
    })
}

/// Returns a receiver of no derived rows, for a reader that no sequencer publishes rows to.
fn no_rows() -> watch::Receiver<DerivedRows> {
    watch::channel(DerivedRows::default()).1
}

#[cfg(test)]
mod tests;
