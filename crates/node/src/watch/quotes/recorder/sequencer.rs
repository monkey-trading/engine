//! This module runs the recording sequencer, which answers the watcher's venue connections and feeds every quote they
//! read into the record.
//!
//! The connections ask a sequencer questions, such as a market's hours or the quote the engine holds. The recording
//! sequencer answers them from a private engine, in the same way as the trading server's sequencer answers them. Every
//! quote that a connection reads enters the record here, even one that arrives too late for the engine to apply it. The
//! engine runs protocol version `V23`, which stores each quote as its venue stamped it, and names no sources in a
//! listing.
//!
//! # Listings
//!
//! The engine lists each market from the newest listing that the recorder knows. That is the node config's genesis
//! spec, replaced by each later listing that the copy applies.
//!
//! The engine is replaced by a fresh one in two cases:
//!
//! - It rejects a relisting, such as one that drops the contract it started on.
//! - A futures market is left on a contract whose next contract has rolled in. That happens after a relisting, or when
//!   a roll time passes with no gap measured to roll on.
//!
//! The fresh engine lists every market's newest spec at the current time, in the same way as a start lists the genesis
//! markets. Each futures market is listed on the last contract whose roll time has passed. The engine's hours, the
//! contracts it names and its front therefore follow the trading server's listing. The connections and the record go
//! on running across the change. The quotes that the old engine held are lost.
//!
//! This module does not judge any quote. The checker does that.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use engine_core::Engine;
use engine_core::auth::{ClientAuth, Operator};
use engine_core::command::{AdminCommand, Command, Sequenced};
use engine_core::event::Event;
use engine_core::market::MarketSpec;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{AccountId, MarketId, Millis};
use tokio::sync::mpsc;
use tokio::time::{MissedTickBehavior, interval};
use tracing::{debug, info, warn};

use crate::clock::Clock;
use crate::sequencer::Request;
use crate::watch::quotes::{Record, SeriesKey};

/// The operator that the private engine records. No command that the engine applies is signed, so the key is never
/// checked.
const OPERATOR: &str = "0x4242424242424242424242424242424242424242";

/// How often the engine is checked for a futures market whose next contract's roll time has passed, once a minute.
pub(super) const FRONT_CHECK: Duration = Duration::from_secs(60);

/// A private engine, with the newest listing of each market that it lists from, the record it feeds, and the clock
/// that timestamps what it applies.
pub(super) struct Sequencer {
    engine: Engine,
    next_seq: u64,
    /// Each market's newest spec, in the order in which the recorder first heard of the market. The engine lists the
    /// markets in this order.
    specs: Vec<MarketSpec>,
    /// Each market whose newest spec the engine rejects, with the reason. Each rejection is therefore logged once.
    refused: BTreeMap<MarketId, String>,
    record: Arc<Mutex<Record>>,
    clock: Arc<dyn Clock>,
}

impl Sequencer {
    /// Returns a sequencer whose engine runs `V23`, with each of `markets` listed. `V23` stores each quote as its venue
    /// stamped it, and names no sources in a listing.
    /// # Panics
    /// Panics if the engine rejects one of the setup commands. Those commands are fixed, and they come at the start of
    /// every engine's life.
    pub(super) fn new(markets: Vec<MarketSpec>, record: Arc<Mutex<Record>>, clock: Arc<dyn Clock>) -> Self {
        let mut this =
            Self { engine: Engine::new(), next_seq: 0, specs: Vec::new(), refused: BTreeMap::new(), record, clock };
        this.start_engine();
        for market in markets {
            this.list(market);
        }
        this
    }

    /// Replaces the engine with a fresh one running `V23`, with no market listed.
    /// # Panics
    /// Panics if the engine rejects one of the setup commands, in the same way as `new`.
    fn start_engine(&mut self) {
        (self.engine, self.next_seq) = (Engine::new(), 0);
        let address: AccountId = OPERATOR.parse().expect("the fixed operator address parses");
        let operator = Operator { address, chain_id: 1, vault: address, pq_key_id: None };
        for admin in [
            AdminCommand::SetClientAuth(ClientAuth::Unsigned),
            AdminCommand::SetOperator(operator),
            AdminCommand::ActivateProtocol { version: ProtocolVersion::V23 },
        ] {
            let events = self.try_apply(Command::Admin(admin)).expect("the recorder's engine takes its setup commands");
            assert!(!rejected(&events), "the recorder's engine refused a setup command: {events:?}");
        }
    }

    /// Lists `spec`, the newest listing of its market, in the same way as a log at `V23` lists a market. A relisting
    /// that the engine rejects has every market listed afresh (`relist`). So does a listing that leaves a futures
    /// market on a contract whose next contract has rolled in. A new listing that the engine rejects is logged, and the
    /// market's quotes are not applied.
    pub(super) fn list(&mut self, spec: MarketSpec) {
        let market = spec.id;
        let relisting = self.engine.markets().contains_key(&market);
        match self.specs.iter_mut().find(|kept| kept.id == market) {
            Some(kept) => *kept = spec.clone(),
            None => self.specs.push(spec.clone()),
        }
        match self.upsert(spec) {
            Some(reason) if relisting => {
                info!(
                    market,
                    reason,
                    "the recorder's engine refused a relisting, so it lists every market afresh from its newest listing"
                );
                self.relist();
            }
            Some(reason) => self.note_refused(market, reason),
            None => {
                self.refused.remove(&market);
                self.follow_fronts();
            }
        }
    }

    /// Lists every market afresh from its newest spec when a market is priced from a contract whose next contract has
    /// rolled in. An engine that measured no gap between the two contracts never leaves such a contract by itself.
    fn follow_fronts(&mut self) {
        let now = self.clock.now_ms().max(self.engine.now());
        let behind = self.engine.markets().iter().find_map(|(id, market)| {
            let next = market.next_contract()?;
            (next.from.timestamp_millis() <= now).then(|| (*id, next.contract.clone()))
        });
        if let Some((market, next)) = behind {
            info!(
                market,
                next,
                "the recorder's engine prices a market from a contract that has rolled off, so it lists every market afresh"
            );
            self.relist();
        }
    }

    /// Replaces the engine with a fresh one that lists every market's newest spec at the current time, in the order in
    /// which the recorder heard of them. The listing runs again in passes while a pass lists more markets. A market
    /// listed in terms of another market therefore follows that market. A spec that the fresh engine rejects leaves its
    /// market unlisted, and the rejection is logged once.
    fn relist(&mut self) {
        self.start_engine();
        let mut left = self.specs.clone();
        let refused = loop {
            let count = left.len();
            let refused: Vec<(MarketSpec, String)> =
                left.into_iter().filter_map(|spec| self.upsert(spec.clone()).map(|reason| (spec, reason))).collect();
            if refused.is_empty() || refused.len() == count {
                break refused;
            }
            left = refused.into_iter().map(|(spec, _)| spec).collect();
        };
        self.refused.retain(|id, _| refused.iter().any(|(spec, _)| spec.id == *id));
        for (spec, reason) in refused {
            self.note_refused(spec.id, reason);
        }
    }

    /// Logs that the engine rejects `market`'s newest spec for `reason`, once for each reason.
    fn note_refused(&mut self, market: MarketId, reason: String) {
        if self.refused.get(&market) != Some(&reason) {
            warn!(
                market,
                reason,
                "the recorder's engine refuses the market's newest listing, so it leaves the market unlisted and \
                 expects none of its symbols to quote"
            );
            self.refused.insert(market, reason);
        }
    }

    /// Applies a listing of `spec` with no sources. Returns the engine's reason when it rejects the listing, and `None`
    /// otherwise.
    fn upsert(&mut self, spec: MarketSpec) -> Option<String> {
        let cmd = Command::Admin(AdminCommand::UpsertMarket(MarketSpec { sources: Vec::new(), ..spec }));
        match self.try_apply(cmd) {
            Ok(events) => events.into_iter().find_map(|event| match event {
                Event::AdminRejected { reason } => Some(reason),
                _ => None,
            }),
            Err(reason) => Some(reason),
        }
    }

    /// Applies `cmd` at the clock's time, or at the engine's time when that is later.
    /// Error cases:
    /// - The engine rejects the command outright. Nothing then changes.
    fn try_apply(&mut self, cmd: Command) -> Result<Vec<Event>, String> {
        let ts: Millis = self.clock.now_ms().max(self.engine.now());
        let events = self.engine.apply(&Sequenced { seq: self.next_seq, ts, cmd }).map_err(|e| e.to_string())?;
        self.next_seq += 1;
        Ok(events)
    }

    /// Runs `try_apply`. A rejection is logged, and returns no events.
    fn apply(&mut self, cmd: Command) -> Vec<Event> {
        self.try_apply(cmd).unwrap_or_else(|reason| {
            debug!(reason, "the recorder's engine refused a command");
            Vec::new()
        })
    }

    /// Records each quote of `cmd`, a price command, under its source, market and contract. Does nothing for any other
    /// command.
    fn record(&self, cmd: &Command) {
        let Command::Prices { market, quotes } = cmd else { return };
        let mut record = self.record.lock().unwrap_or_else(PoisonError::into_inner);
        for quote in quotes {
            let key = SeriesKey { source: quote.source.clone(), market: *market, contract: quote.contract.clone() };
            record.insert(&key, quote.mid, quote.ts);
        }
    }

    /// Answers the connections' requests, and lists each listing that `listings` brings. Every `FRONT_CHECK`, it also
    /// follows the roll times of the markets priced from futures (`follow_fronts`). Runs until every connection has
    /// gone, or until the recorder is dropped.
    pub(super) async fn run(
        mut self,
        mut requests: mpsc::Receiver<Request>,
        mut listings: mpsc::UnboundedReceiver<MarketSpec>,
    ) {
        let mut fronts = interval(FRONT_CHECK);
        fronts.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = fronts.tick() => self.follow_fronts(),
                spec = listings.recv() => match spec {
                    Some(spec) => self.list(spec),
                    // The recorder was dropped, and its tasks are aborted with it.
                    None => return,
                },
                request = requests.recv() => match request {
                    Some(Request::Query(query)) => query(&self.engine),
                    Some(Request::Quote { cmd, not_after, .. }) => {
                        // The record takes every book, however late it arrives.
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

/// Returns whether `events` reject an admin command.
fn rejected(events: &[Event]) -> bool {
    events.iter().any(|event| matches!(event, Event::AdminRejected { .. }))
}
