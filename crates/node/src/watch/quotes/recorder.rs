//! The watcher's venue connections: each connection of the trading server's `[feeds.venues]` the watcher holds keys
//! for, opened with the node's own adapters, every quote it reads taken into the record.

use std::sync::{Arc, Mutex};

use engine_core::market::MarketSpec;

use super::{QuotesSection, Record};
use crate::clock::Clock;

/// The running connections and the engine that answers their questions.
pub(crate) struct Recorder {}

impl Recorder {
    /// Opens the connections `section`'s node config names, each feeding `record`.
    /// Error cases:
    /// - the node config cannot be read
    pub(crate) fn start(
        _section: &QuotesSection,
        _record: Arc<Mutex<Record>>,
        _clock: Arc<dyn Clock>,
    ) -> anyhow::Result<Self> {
        Ok(Self {})
    }

    /// Lists `spec` in the engine the connections ask, as the copy of the log applied it.
    pub(crate) fn listed(&self, _spec: MarketSpec) {}
}
