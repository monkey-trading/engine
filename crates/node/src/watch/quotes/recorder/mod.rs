//! This module opens the watcher's venue connections, which fill the record with every quote that they read.
//!
//! The watcher opens each connection of the trading server's `[feeds.venues]` that it holds keys for, with the node's
//! own feed adapters. A connection that names no key, such as a crypto venue's, opens with none. A connection whose
//! key is not given is not opened, and its sources' quotes are reported as unchecked.
//!
//! # The private engine
//!
//! The connections send their quotes where the trading server's sequencer would read them. Here a private engine reads
//! them (`sequencer`). It takes each quote into the record by its venue's time, and then applies the command. The
//! connection's later questions, such as a market's hours or the quote the engine holds, are therefore answered in the
//! same way as on the node. The engine lists each market from the newest listing that the recorder knows. It lists the
//! market afresh when a relisting would leave it on an older listing, or on a contract that has rolled off.
//!
//! # What the feeds send
//!
//! Each feed sends the quotes of every configured symbol, whatever the private engine's listing or hours say of it
//! (`held`). The trading server's feeds hold such quotes back when their engine does not accept them. The record still
//! needs them, because the trading server may price from them. A symbol that the engine does not accept is not
//! expected to quote, and no alert names it. The feeds re-date a quiet book at each answered ping, whatever the
//! market's hours say (`feeds::venue::standing`).
//!
//! This module does not judge any quote. The checker (`checker`) does that.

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

/// The most requests that the connections may have waiting for the engine, 65,536, as many as the trading server's
/// channel holds.
const CHANNEL_CAPACITY: usize = 65_536;

/// How often a connection may send a symbol's quote, 10 ms. That is nearly every book update, so the record sees each
/// book.
const SPACING: Duration = Duration::from_millis(10);

/// Returns the switch that each connection's feed holds. The feed is live from the outset. It sends the quotes of
/// every configured symbol, whatever the private engine's listing says of the symbol. The trading server's feeds hold
/// such quotes back when their engine does not accept them.
///
/// The private engine follows the trading server's listings. A contract that it does not accept at the moment, or a
/// market whose newest listing it rejects, may still be one that the trading server prices from. The record must hold
/// such quotes. The engine rejects such a quote, but the record has taken the quote by then. Such a symbol is not
/// expected to quote, so it is never counted silent or resubscribed, and no alert names it.
fn held() -> Held {
    Held { send_held: true, ..Held::never() }
}

/// The running connections and the engine that answers their questions.
pub(crate) struct Recorder {
    /// The recording sequencer's task, followed by each connection's task.
    tasks: Vec<JoinHandle<()>>,
    /// The channel through which `listed` sends a listing to the sequencer.
    listings: mpsc::UnboundedSender<MarketSpec>,
    /// The connections not opened for want of a key, each given as its venue and URL.
    unopened: Vec<String>,
}

impl Recorder {
    /// Opens the connections of `venues` that the watcher holds keys for in `section`, each feeding `record`. Lists
    /// `markets` in the engine that answers the connections. A connection whose key is not given is not opened, and its
    /// series are not declared.
    /// Error cases:
    /// - A key file cannot be read or holds no legal value.
    /// - The venues' TLS configuration cannot be built.
    /// - No connection can open, because each lacks a key that it names.
    pub(crate) fn start(
        section: &QuotesSection,
        (venues, markets): (VenuesSection, Vec<MarketSpec>),
        record: Arc<Mutex<Record>>,
        clock: Arc<dyn Clock>,
    ) -> anyhow::Result<Self> {
        let keys = config::keys(section)?;
        Self::open(venues, markets, &keys, record, clock)
    }

    /// Runs `start` over the connections and markets already read, and the keys already loaded.
    /// Error cases:
    /// - The venues' TLS configuration cannot be built.
    /// - No connection can open, because each lacks a key that it names.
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

    /// Lists `spec` in the engine that the connections ask, as the copy of the log applied it. `spec` is a listing
    /// after genesis.
    pub(crate) fn listed(&self, spec: MarketSpec) {
        // A send fails only once the engine's task has stopped. `running` reports that.
        let _ = self.listings.send(spec);
    }

    /// Returns whether the engine's task and every connection's task are still running.
    pub(crate) fn running(&self) -> bool {
        self.tasks.iter().all(|task| !task.is_finished())
    }

    /// Returns the connections not opened for want of a key, each given as its venue and URL.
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

/// Returns `conn`'s credentials from the keys that the watcher holds, decided by the node's own rules. A variable that
/// the connection names is read from the watcher's keys under its name, never from the environment.
/// Error cases:
/// - The connection names a delivered secret or a variable that the watcher was not given.
/// - The connection's credentials cannot be built.
fn credentials(
    conn: &VenueConnection,
    keys: &Keys,
    tls: &rustls::ClientConfig,
    timeout: Duration,
) -> anyhow::Result<Credentials> {
    // `credentials_with` reads a missing API key as a public connection, which a vendor would reject.
    let given = !keys.delivered.withholds(conn) && variables(conn).all(|var| keys.variables.contains_key(var));
    anyhow::ensure!(given, "a key the connection names is not given");
    keys.delivered
        .credentials_with(conn, tls, timeout, |var| keys.variables.get(var).map(|value| value.expose().to_owned()))
}

/// Returns the venue of each connection in `venues` that opens under the keys that `section` gives. A connection opens
/// when it names no key, or only keys that `section.keys` holds. A variable that it names must be held under that
/// variable's name.
pub(in crate::watch::quotes) fn opening(section: &QuotesSection, venues: &VenuesSection) -> Vec<&'static str> {
    let given = |conn: &&VenueConnection| {
        conn.secret_fields().all(|(_, name)| section.keys.contains_key(&name.to_string()))
            && variables(conn).all(|var| section.keys.contains_key(var))
    };
    venues.connections.iter().filter(given).map(|conn| conn.venue.name()).collect()
}

/// Returns the environment variables that `conn` names for its keys. The watcher reads them from its own keys alone.
fn variables(conn: &VenueConnection) -> impl Iterator<Item = &String> {
    let pair = conn.key_pair.iter().flat_map(|pair| pair.key_id_env.iter().chain(pair.secret_key_env.iter()));
    conn.api_key_env.iter().chain(pair)
}

#[cfg(test)]
mod tests;
