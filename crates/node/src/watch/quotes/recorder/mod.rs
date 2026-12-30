//! The watcher's venue connections: each connection of the trading server's `[feeds.venues]` the watcher holds keys
//! for, opened with the node's own adapters, every quote it reads taken into the record.
//!
//! The connections send their quotes where the trading server's sequencer would read them. Here a private engine reads
//! them (`sequencer`): it takes each quote into the record by its venue's time and applies the command, so the
//! connection's later questions (a market's hours, the quote the engine holds) are answered as they are on the node.
//! It lists each market from the newest listing the recorder knows, listed afresh when a relisting would leave it on an
//! older one or on a contract that has rolled off.

mod config;
mod sequencer;

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use engine_core::market::MarketSpec;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{info, warn};

use crate::clock::Clock;
use crate::config::{VenueConnection, VenuesSection};
use crate::feeds::status::FeedStatus;
use crate::feeds::venue::{self, Credentials, Held, Timing};
use crate::watch::quotes::recorder::config::Keys;
use crate::watch::quotes::recorder::sequencer::Sequencer;
use crate::watch::quotes::{QuotesSection, Record, SeriesKey};

pub(in crate::watch::quotes) use crate::watch::quotes::recorder::config::read_node_config;

/// The requests the connections may have waiting for the engine, as the trading server's channel holds.
const CHANNEL_CAPACITY: usize = 65_536;

/// How often a connection may send a symbol's quote: nearly every book update, so the record sees each book.
const SPACING: Duration = Duration::from_millis(10);

/// The switch each connection's feed holds: live from the outset, and sending the quotes of every configured symbol,
/// whatever the private engine's listing says of it, which the trading server's feeds hold back when their engine does
/// not take it. The private engine follows the trading server's listings, but a contract it does not take now, or a
/// market whose newest listing it refuses, may still be one the trading server prices from, and the record must hold
/// it; the engine refuses such a quote, but the record has taken it by then. Such a symbol is not expected to quote, so
/// it is never silent or resubscribed, and no alert names it.
fn held() -> Held {
    Held { send_held: true, ..Held::never() }
}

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
    /// Opens the connections of `venues` that the watcher holds keys for in `section`, each feeding `record`, and lists
    /// `markets` in the engine that answers them. A connection whose key is not given is not opened, and its series
    /// are not declared.
    /// Error cases:
    /// - a key file cannot be read or holds no legal value
    /// - the venues' TLS configuration cannot be built
    /// - no connection can open, each lacking a key it names
    pub(crate) fn start(
        section: &QuotesSection,
        (venues, markets): (VenuesSection, Vec<MarketSpec>),
        record: Arc<Mutex<Record>>,
        clock: Arc<dyn Clock>,
    ) -> anyhow::Result<Self> {
        let keys = config::keys(section)?;
        Self::open(venues, markets, &keys, record, clock)
    }

    /// `start`, over the connections and markets already read and the keys already loaded.
    /// Error cases:
    /// - the venues' TLS configuration cannot be built
    /// - no connection can open, each lacking a key it names
    fn open(
        venues: VenuesSection,
        markets: Vec<MarketSpec>,
        keys: &Keys,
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
            let credentials = match credentials(&conn, keys, &tls, timing.timeout) {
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
            let quotes = (tx.clone(), held(), clock.clone());
            let (tls, status) = (tls.clone(), status.clone());
            tasks.push(tokio::spawn(async move {
                let ended = venue::run_reporting(conn, credentials, timing, tls, quotes, (status, index), None).await;
                warn!(venue = name, ?ended, "a recording venue connection stopped");
            }));
        }
        if tasks.len() == 1 {
            tasks.iter().for_each(JoinHandle::abort);
            anyhow::bail!(
                "no connection of the node config opens, for want of the keys they name: {}",
                unopened.join(", ")
            );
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

impl Drop for Recorder {
    /// Stops the engine's task and every connection's.
    fn drop(&mut self) {
        self.tasks.iter().for_each(JoinHandle::abort);
    }
}

/// `conn`'s credentials from the keys the watcher holds, decided by the node's own rules: a variable the connection
/// names is read from the watcher's keys under its name, never from the environment.
/// Error cases:
/// - the connection names a delivered secret or a variable the watcher was not given, or its credentials cannot be
///   built
fn credentials(
    conn: &VenueConnection,
    keys: &Keys,
    tls: &rustls::ClientConfig,
    timeout: Duration,
) -> anyhow::Result<Credentials> {
    // A missing API key reads as a public connection to `credentials_with`, which a vendor would refuse.
    let given = !keys.delivered.withholds(conn) && variables(conn).all(|var| keys.variables.contains_key(var));
    anyhow::ensure!(given, "a key the connection names is not given");
    keys.delivered
        .credentials_with(conn, tls, timeout, |var| keys.variables.get(var).map(|value| value.expose().to_owned()))
}

/// The venue of each connection in `venues` that opens under the keys `section` gives: one naming no key, or only
/// keys `section.keys` holds, a variable it names under that variable's name.
pub(in crate::watch::quotes) fn opening(section: &QuotesSection, venues: &VenuesSection) -> Vec<&'static str> {
    let given = |conn: &&VenueConnection| {
        conn.secret_fields().all(|(_, name)| section.keys.contains_key(&name.to_string()))
            && variables(conn).all(|var| section.keys.contains_key(var))
    };
    venues.connections.iter().filter(given).map(|conn| conn.venue.name()).collect()
}

/// The environment variables `conn` names for its keys, which the watcher reads from its own keys alone.
fn variables(conn: &VenueConnection) -> impl Iterator<Item = &String> {
    let pair = conn.key_pair.iter().flat_map(|pair| pair.key_id_env.iter().chain(pair.secret_key_env.iter()));
    conn.api_key_env.iter().chain(pair)
}

#[cfg(test)]
mod tests;
