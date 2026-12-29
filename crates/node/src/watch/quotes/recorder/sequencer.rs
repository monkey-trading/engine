//! The recording sequencer: the private engine the watcher's venue connections ask their questions of, as the trading
//! server's sequencer answers them, and the point where every quote a connection reads enters the record.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use engine_core::Engine;
use engine_core::auth::{ClientAuth, Operator};
use engine_core::command::{AdminCommand, Command, Sequenced};
use engine_core::event::Event;
use engine_core::market::MarketSpec;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{AccountId, Millis};
use tokio::sync::mpsc;
use tracing::debug;

use crate::clock::Clock;
use crate::sequencer::Request;
use crate::watch::quotes::{Record, SeriesKey};

/// The operator the private engine records. No command it applies is signed, so the key is never checked.
const OPERATOR: &str = "0x4242424242424242424242424242424242424242";

/// A private engine, the record it feeds, and the clock that stamps what it applies.
pub(super) struct Sequencer {
    engine: Engine,
    next_seq: u64,
    record: Arc<Mutex<Record>>,
    clock: Arc<dyn Clock>,
}

impl Sequencer {
    /// An engine running `V23`, which stores each quote as its venue stamped it and names no sources in a listing,
    /// with each of `markets` listed.
    pub(super) fn new(markets: Vec<MarketSpec>, record: Arc<Mutex<Record>>, clock: Arc<dyn Clock>) -> Self {
        let mut this = Self { engine: Engine::new(), next_seq: 0, record, clock };
        let address: AccountId = OPERATOR.parse().expect("the fixed operator address parses");
        let operator = Operator { address, chain_id: 1, vault: address, pq_key_id: None };
        for admin in [
            AdminCommand::SetClientAuth(ClientAuth::Unsigned),
            AdminCommand::SetOperator(operator),
            AdminCommand::ActivateProtocol { version: ProtocolVersion::V23 },
        ] {
            let events = this.apply(Command::Admin(admin));
            debug_assert!(!rejected(&events), "{events:?}");
        }
        for market in markets {
            this.list(market);
        }
        this
    }

    /// Lists `spec` with no sources, as a log at `V23` lists a market; a refusal is logged and changes nothing.
    pub(super) fn list(&mut self, spec: MarketSpec) {
        let market = spec.id;
        let events = self.apply(Command::Admin(AdminCommand::UpsertMarket(MarketSpec { sources: Vec::new(), ..spec })));
        if rejected(&events) {
            debug!(market, ?events, "the recorder's engine refused a listing");
        }
    }

    /// Applies `cmd` at the clock's time, or the engine's if that is later. A command the engine refuses outright
    /// changes nothing and gives no events.
    fn apply(&mut self, cmd: Command) -> Vec<Event> {
        let ts: Millis = self.clock.now_ms().max(self.engine.now());
        match self.engine.apply(&Sequenced { seq: self.next_seq, ts, cmd }) {
            Ok(events) => {
                self.next_seq += 1;
                events
            }
            Err(e) => {
                debug!(error = %e, "the recorder's engine refused a command");
                Vec::new()
            }
        }
    }

    /// Takes each quote of `cmd`, a price command, into the record under its source, market and contract.
    fn record(&self, cmd: &Command) {
        let Command::Prices { market, quotes } = cmd else { return };
        let mut record = self.record.lock().unwrap_or_else(PoisonError::into_inner);
        for quote in quotes {
            let key = SeriesKey { source: quote.source.clone(), market: *market, contract: quote.contract.clone() };
            record.insert(&key, quote.mid, quote.ts);
        }
    }

    /// Answers the connections' requests and takes the listings `listings` brings, until every connection has gone.
    pub(super) async fn run(
        mut self,
        mut requests: mpsc::Receiver<Request>,
        mut listings: mpsc::UnboundedReceiver<MarketSpec>,
    ) {
        loop {
            tokio::select! {
                spec = listings.recv() => match spec {
                    Some(spec) => self.list(spec),
                    // The recorder was dropped; its tasks are aborted with it.
                    None => return,
                },
                request = requests.recv() => match request {
                    Some(Request::Query(query)) => query(&self.engine),
                    Some(Request::Quote { cmd, not_after, .. }) => {
                        // The record sees every book, however late it comes.
                        self.record(&cmd);
                        if Instant::now() <= not_after {
                            self.apply(cmd);
                        }
                    }
                    Some(_) => debug!("the recorder's engine ignored a request no venue connection sends"),
                    None => return,
                },
            }
        }
    }
}

/// Whether `events` refuse an admin command.
fn rejected(events: &[Event]) -> bool {
    events.iter().any(|event| matches!(event, Event::AdminRejected { .. }))
}
