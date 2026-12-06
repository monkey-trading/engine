//! How the node connects the history index: its reader, the feed that takes the log's commands, and the deriver
//! that finds each command's derived rows and strike terms.

use std::sync::Arc;

use prometheus_client::metrics::counter::Counter;
use tokio::sync::{Semaphore, broadcast, watch};

use crate::api::Feed;
use crate::config::NodeConfig;
use crate::history::binaries::BinaryTerms;
use crate::history::derived::{DerivedRows, Deriver, RowsStore};
use crate::history::{History, Reader};
use crate::log::Manifest;
use crate::sequencer::StreamMsg;
use crate::tee::EnclaveKey;

/// What the history's connections are made from.
pub(super) struct Wiring<'a> {
    pub cfg: &'a NodeConfig,
    pub key: &'a EnclaveKey,
    pub derived: &'a watch::Receiver<DerivedRows>,
    pub stream: &'a broadcast::Sender<Arc<StreamMsg>>,
    pub manifest: &'a watch::Receiver<Manifest>,
}

impl Wiring<'_> {
    /// The history's reader, feed and deriver, counting full replays in `full_replays`. The strike terms file is
    /// authenticated under a key `key` derives.
    /// Error cases:
    /// - the history retention is invalid
    pub(super) fn history(
        &self,
        history: &History,
        backfills: &Arc<Semaphore>,
        full_replays: Counter,
    ) -> anyhow::Result<(Reader, Feed, Deriver)> {
        let Self { cfg, key, derived, stream, manifest } = self;
        let daily = cfg.daily_snapshots.as_ref().map(|daily| daily.dir.clone());
        let retention = cfg.history.retention_ms()?;
        let rows = Arc::new(RowsStore::new(&cfg.history.dir, retention).with_snapshots(daily.clone()));
        let terms = Arc::new(BinaryTerms::open(&cfg.history.dir, retention, &key.marks_key()));
        let reader = history.reader().with_derived((*derived).clone(), Some(rows.clone())).with_terms(terms.clone());
        let log_dir = &cfg.node.log_dir;
        let feed = Feed::new(
            stream.subscribe(),
            log_dir.clone(),
            (*manifest).clone(),
            backfills.clone(),
            Some(history.resume_at()),
        );
        let deriver = Deriver::new((*derived).clone(), Some((log_dir.clone(), (*manifest).clone())));
        let deriver = deriver.storing(rows, full_replays).with_snapshots(daily).with_terms(terms);
        Ok((reader, feed, deriver))
    }
}
