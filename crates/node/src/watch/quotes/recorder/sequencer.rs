//! The recording sequencer: the private engine the watcher's venue connections ask their questions of, as the trading
//! server's sequencer answers them, and the point where every quote a connection reads enters the record.
//!
//! The engine lists each market from the newest listing the recorder knows: the node config's genesis spec, replaced by
//! each later listing the copy applies. When it refuses a relisting, as one that drops the contract it started on, or a
//! futures market is left on a contract whose next has rolled in (after a relisting, or as a roll time passes with no
//! gap measured to roll on), it is replaced by a fresh engine that lists every market's newest spec at the current
//! time, as a start lists the genesis markets: each on the last contract whose roll time has passed. So its hours, the
//! contracts it names and its front follow the trading server's listing. The connections and the record run on across
//! the change, and the quotes the old engine held are lost.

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

/// The operator the private engine records. No command it applies is signed, so the key is never checked.
const OPERATOR: &str = "0x4242424242424242424242424242424242424242";

/// How often the engine is checked for a futures market whose next contract's roll time has passed.
pub(super) const FRONT_CHECK: Duration = Duration::from_secs(60);

/// A private engine, the newest listing of each market it lists from, the record it feeds, and the clock that stamps
/// what it applies.
pub(super) struct Sequencer {
    engine: Engine,
    next_seq: u64,
    /// Each market's newest spec, in the order the recorder first heard of it, the order the engine lists them in.
    specs: Vec<MarketSpec>,
    /// Each market whose newest spec the engine refuses, with its reason, so each refusal is logged once.
    refused: BTreeMap<MarketId, String>,
    record: Arc<Mutex<Record>>,
    clock: Arc<dyn Clock>,
}

impl Sequencer {
    /// An engine running `V23`, which stores each quote as its venue stamped it and names no sources in a listing,
    /// with each of `markets` listed.
    /// # Panics
    /// If the engine refuses one of the setup commands, which are fixed and sit at the start of every engine's life.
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
    /// If the engine refuses one of the setup commands, as `new`.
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

    /// Lists `spec`, the newest listing of its market, as a log at `V23` lists a market. A relisting the engine refuses,
    /// or one that leaves a futures market on a contract whose next has rolled in, has every market listed afresh
    /// (`relist`); a new listing it refuses is logged, and the market's quotes are not applied.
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

    /// Lists every market afresh from its newest spec when one is priced from a contract whose next has rolled in, which
    /// an engine that measured no gap between the two never leaves.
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

    /// Replaces the engine with a fresh one listing every market's newest spec at the current time, in the order the
    /// recorder heard of them, again in passes while a pass lists more, so a market listed in terms of another follows
    /// it. A spec the fresh engine refuses leaves its market unlisted, logged once.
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

    /// Logs that the engine refuses `market`'s newest spec for `reason`, once for each reason.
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

    /// Applies a listing of `spec` with no sources; the engine's reason when it refuses it.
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

    /// Applies `cmd` at the clock's time, or the engine's if that is later.
    /// Error cases:
    /// - the engine refuses the command outright, which changes nothing
    fn try_apply(&mut self, cmd: Command) -> Result<Vec<Event>, String> {
        let ts: Millis = self.clock.now_ms().max(self.engine.now());
        let events = self.engine.apply(&Sequenced { seq: self.next_seq, ts, cmd }).map_err(|e| e.to_string())?;
        self.next_seq += 1;
        Ok(events)
    }

    /// `try_apply`, a refusal logged and given no events.
    fn apply(&mut self, cmd: Command) -> Vec<Event> {
        self.try_apply(cmd).unwrap_or_else(|reason| {
            debug!(reason, "the recorder's engine refused a command");
            Vec::new()
        })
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

    /// Answers the connections' requests and takes the listings `listings` brings, until every connection has gone, and
    /// every `FRONT_CHECK` follows the roll times of the markets priced from futures (`follow_fronts`).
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
