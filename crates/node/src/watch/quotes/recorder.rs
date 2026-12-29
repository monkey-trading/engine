//! The watcher's venue connections: each connection of the trading server's `[feeds.venues]` the watcher holds keys
//! for, opened with the node's own adapters, every quote it reads taken into the record.
//!
//! The connections send their quotes where the trading server's sequencer would read them. Here a private engine reads
//! them (`sequencer`): it takes each quote into the record by its venue's time and applies the command, so the
//! connection's later questions (a market's hours, the quote the engine holds) are answered as they are on the node.

mod config;
mod sequencer;
#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::Context;
use engine_core::market::MarketSpec;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{info, warn};

use self::sequencer::Sequencer;
use super::{QuotesSection, Record, SeriesKey};
use crate::clock::Clock;
use crate::config::{VenueConnection, VenuesSection};
use crate::feeds::status::FeedStatus;
use crate::feeds::venue::{self, Credentials, Held, Timing};
use crate::node::secrets::Delivered;

/// The requests the connections may have waiting for the engine, as the trading server's channel holds.
const CHANNEL_CAPACITY: usize = 65_536;

/// How often a connection may send a symbol's quote: nearly every book update, so the record sees each book.
const SPACING: Duration = Duration::from_millis(10);

/// The running connections and the engine that answers their questions.
pub(crate) struct Recorder {
    /// The recording sequencer's task, then each connection's.
    tasks: Vec<JoinHandle<()>>,
    /// Where `listed` sends a listing to the sequencer.
    listings: mpsc::UnboundedSender<MarketSpec>,
    /// The connections not opened, each as its venue and URL, for want of a key.
    unopened: Vec<String>,
}

impl Recorder {
    /// Opens the connections `section`'s node config names that the watcher holds keys for, each feeding `record`,
    /// and lists the markets its `[genesis]` names in the engine that answers them. A connection whose key is not
    /// given is not opened, and its series are not declared.
    /// Error cases:
    /// - the node config cannot be read, or a key file cannot be read or holds no legal value
    /// - the venues' TLS configuration cannot be built
    pub(crate) fn start(
        section: &QuotesSection,
        record: Arc<Mutex<Record>>,
        clock: Arc<dyn Clock>,
    ) -> anyhow::Result<Self> {
        let (venues, markets) = config::read_node_config(&section.node_config).context("quotes.node_config")?;
        let delivered = config::delivered(section)?;
        Self::open(venues, markets, &delivered, record, clock)
    }

    /// `start`, over the connections and markets already read and the keys already loaded.
    /// Error cases:
    /// - the venues' TLS configuration cannot be built
    fn open(
        venues: VenuesSection,
        markets: Vec<MarketSpec>,
        delivered: &Delivered,
        record: Arc<Mutex<Record>>,
        clock: Arc<dyn Clock>,
    ) -> anyhow::Result<Self> {
        let mut timing = Timing::for_venues(&venues);
        timing.interval = SPACING;
        let tls = venue::tls_config()?;
        let (tx, requests) = mpsc::channel(CHANNEL_CAPACITY);
        let (listing_tx, listings) = mpsc::unbounded_channel();
        let engine = Sequencer::new(markets, record.clone(), clock.clone());
        let mut tasks = vec![tokio::spawn(engine.run(requests, listings))];
        let (status, mut unopened) = (FeedStatus::default(), Vec::new());
        for (index, conn) in venues.connections.into_iter().enumerate() {
            let name = conn.venue.name();
            let credentials = match credentials(&conn, delivered, &tls, timing.timeout) {
                Ok(credentials) => credentials,
                Err(reason) => {
                    warn!(venue = name, url = %conn.url, %reason, "no key for this connection, so none of its sources is recorded");
                    unopened.push(format!("{name} {}", conn.url));
                    continue;
                }
            };
            {
                let mut record = record.lock().unwrap_or_else(PoisonError::into_inner);
                for symbol in &conn.symbols {
                    record.declare(SeriesKey {
                        source: name.to_owned(),
                        market: symbol.market,
                        contract: symbol.contract.clone(),
                    });
                }
            }
            info!(venue = name, url = %conn.url, symbols = conn.symbols.len(), "recording venue connection");
            let quotes = (tx.clone(), Held::never(), clock.clone());
            let (tls, status) = (tls.clone(), status.clone());
            tasks.push(tokio::spawn(async move {
                let ended = venue::run_reporting(conn, credentials, timing, tls, quotes, (status, index), None).await;
                warn!(venue = name, ?ended, "a recording venue connection stopped");
            }));
        }
        Ok(Self { tasks, listings: listing_tx, unopened })
    }

    /// Lists `spec` in the engine the connections ask, as the copy of the log applied it (a listing after genesis).
    pub(crate) fn listed(&self, spec: MarketSpec) {
        // A send fails only once the engine's task has stopped, which `running` reports.
        let _ = self.listings.send(spec);
    }

    /// Whether the engine's task and every connection's task are still running.
    pub(crate) fn running(&self) -> bool {
        self.tasks.iter().all(|task| !task.is_finished())
    }

    /// The connections not opened for want of a key, each as its venue and URL.
    pub(crate) fn unopened(&self) -> &[String] {
        &self.unopened
    }
}

/// `conn`'s credentials from the keys the watcher holds, decided by the node's own rules.
/// Error cases:
/// - the connection names a delivered secret the watcher was not given, or its credentials cannot be built
fn credentials(
    conn: &VenueConnection,
    delivered: &Delivered,
    tls: &rustls::ClientConfig,
    timeout: Duration,
) -> anyhow::Result<Credentials> {
    // A missing API key reads as a public connection to `credentials_with`, which a vendor would refuse.
    anyhow::ensure!(!delivered.withholds(conn), "a key the connection names is not given");
    delivered.credentials_with(conn, tls, timeout, |var| std::env::var(var).ok())
}

impl Drop for Recorder {
    /// Stops the engine's task and every connection's.
    fn drop(&mut self) {
        self.tasks.iter().for_each(JoinHandle::abort);
    }
}
