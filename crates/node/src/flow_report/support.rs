//! The harness the flow report's tests share: a dev engine at `V23` that records its commands as a log holds them,
//! and the session of flow the horizon tests read.

use std::path::{Path, PathBuf};

use engine_core::command::{AdminCommand, Command, OrderKind, OrderRequest, Sequenced};
use engine_core::event::Event;
use engine_core::price::SourceQuote;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{AccountId, MarketId, Millis, Side};
use engine_core::{Engine, Fixed};
use serde_json::Value;

use super::*;
use crate::log::CommandEntry;
use crate::test_support::{dev_config, genesis_commands_at, scratch_dir};

pub(super) const T0: Millis = 1_792_504_800_000;
pub(super) const BTC: MarketId = 1;
pub(super) const ETH: MarketId = 2;
pub(super) const A: AccountId = AccountId([7; 20]);
pub(super) const B: AccountId = AccountId([8; 20]);
pub(super) const SECOND: Millis = 1_000;
pub(super) const HOUR: Millis = 3_600_000;
pub(super) const DAY: Millis = 24 * HOUR;
/// The piece's publication.
pub(super) const P: Millis = T0 + 2 * HOUR;

/// A dev engine at `V23`, which takes unsigned orders, and every command it has applied, as a log holds them.
pub(super) struct Session {
    pub(super) engine: Engine,
    pub(super) log: Vec<Sequenced>,
}

impl Session {
    pub(super) fn new() -> Self {
        let cfg = dev_config();
        let mut session = Self { engine: Engine::new(), log: Vec::new() };
        let setup = [
            AdminCommand::SetClientAuth(engine_core::auth::ClientAuth::Unsigned),
            AdminCommand::SetOperator(cfg.operator().unwrap()),
            AdminCommand::ActivateProtocol { version: ProtocolVersion::V23 },
        ];
        for admin in setup {
            session.apply(T0, Command::Admin(admin));
        }
        let mut genesis = genesis_commands_at(&cfg.genesis, ProtocolVersion::V23);
        let capital = genesis.pop().expect("genesis credits house capital");
        for cmd in genesis.into_iter().chain([capital]) {
            session.apply(T0, cmd);
        }
        for account in [A, B] {
            let (amount, chain_ref) = (Fixed::from_int(1_000_000), format!("dep-{account}"));
            session.apply(T0, Command::Deposit { account, amount, chain_ref });
        }
        session
    }

    pub(super) fn apply(&mut self, ts: Millis, cmd: Command) -> Vec<Event> {
        let sequenced = Sequenced { seq: self.engine.last_seq().map_or(0, |seq| seq + 1), ts, cmd };
        let events = self.engine.apply(&sequenced).unwrap();
        self.log.push(sequenced);
        events
    }

    pub(super) fn price(&mut self, market: MarketId, ts: Millis, mid: i64) {
        let mid = Fixed::from_int(mid);
        let quotes = ["a", "b"].map(|source| SourceQuote { source: source.into(), mid, ts, contract: None }).to_vec();
        self.apply(ts, Command::Prices { market, quotes });
    }

    /// `account`'s market order, which must fill, at the index `mid` it prices the market at first.
    pub(super) fn trade(&mut self, market: MarketId, ts: Millis, account: AccountId, side: Side, qty: &str, mid: i64) {
        self.price(market, ts, mid);
        let kind = OrderKind::Market { quoted: Fixed::from_int(mid), max_slippage_bps: None };
        let order = OrderRequest {
            account,
            client_id: ts as u64,
            market,
            side,
            qty: qty.parse().unwrap(),
            kind,
            reduce_only: false,
            auth: None,
            take_profit: None,
            stop_loss: None,
            trail_bps: None,
            guaranteed_stop: false,
        };
        let events = self.apply(ts, Command::PlaceOrder(order));
        assert!(events.iter().any(|event| matches!(event, Event::Fill(_))), "{events:?}");
    }

    /// The operator relists `market` under `symbol`.
    pub(super) fn rename(&mut self, ts: Millis, market: MarketId, symbol: &str) {
        let operator = dev_config().operator().unwrap();
        let key = k256::ecdsa::SigningKey::from_slice(&[0x42; 32]).unwrap();
        let mut spec = self.engine.markets()[&market].spec.clone();
        spec.symbol = symbol.to_owned();
        let nonce = self.engine.next_request_nonce(operator.address);
        let listed = crate::admin::sign(&key, &operator, AdminCommand::UpsertMarket(spec), nonce, ts + 60_000);
        let events = self.apply(ts, Command::SignedAdmin(Box::new(listed)));
        assert!(events.contains(&Event::AdminApplied), "{events:?}");
    }

    /// The log as a file of entries, the form a node writes.
    pub(super) fn write(&self, name: &str) -> PathBuf {
        let dir = scratch_dir(name);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("log.jsonl");
        let lines: Vec<String> = self
            .log
            .iter()
            .map(|sequenced| {
                let entry = CommandEntry { sequenced: sequenced.clone(), events: None, seal: None };
                serde_json::to_string(&LogEntry::Command(entry)).unwrap()
            })
            .collect();
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        path
    }
}

pub(super) fn leg(arg: &str) -> Leg {
    arg.parse().unwrap()
}

pub(super) fn report(path: &Path, legs: &[&str]) -> Value {
    report_in(path, legs, 24)
}

/// The report with a window of `hours` either side of publication.
pub(super) fn report_in(path: &Path, legs: &[&str], hours: u32) -> Value {
    let legs: Vec<Leg> = legs.iter().map(|arg| leg(arg)).collect();
    let window = Window::new(P, NonZeroU32::new(hours).unwrap()).unwrap();
    serde_json::to_value(build(path, &legs, window).unwrap()).unwrap()
}

/// The markouts of a fill row, as the horizons' strings, or their reasons.
pub(super) fn markouts(fill: &Value) -> [String; 3] {
    ["5s", "1h", "1d"].map(|horizon| {
        let m = &fill["markout_bps"][horizon];
        m["bps"].as_str().map_or_else(|| m.as_str().unwrap().to_owned(), str::to_owned)
    })
}

/// One step of a session's flow.
pub(super) enum Step {
    Trade(MarketId, AccountId, Side, &'static str, i64),
    Price(MarketId, i64),
    /// The operator relists the market under a new symbol.
    Rename(MarketId, &'static str),
}

/// Applies `steps` in time order.
pub(super) fn apply_steps(session: &mut Session, mut steps: Vec<(Millis, Step)>) {
    steps.sort_by_key(|(ts, _)| *ts);
    for (ts, step) in steps {
        match step {
            Step::Trade(market, account, side, qty, mid) => session.trade(market, ts, account, side, qty, mid),
            Step::Price(market, mid) => session.price(market, ts, mid),
            Step::Rename(market, symbol) => session.rename(ts, market, symbol),
        }
    }
}

/// A long opened half an hour before publication, and after it a long, a short that opens and a short that closes
/// part of a position in BTC and a long in ETH, each with the index at its horizons set to a known value.
pub(super) fn flow() -> Session {
    use Step::{Price, Trade};
    let mut s = Session::new();
    s.price(ETH, T0 + SECOND, 2_000);
    let before = P - 1_800 * SECOND;
    let (a1, a2, a3, a4) = (P + 60 * SECOND, P + 120 * SECOND, P + 180 * SECOND, P + 240 * SECOND);
    let steps = vec![
        // A buys 1 BTC at 100000: 100100 at 5 s, 100200 at 1 h, 100500 at 1 d.
        (before, Trade(BTC, A, Side::Buy, "1", 100_000)),
        (before + 5 * SECOND, Price(BTC, 100_100)),
        (before + HOUR, Price(BTC, 100_200)),
        (before + DAY, Price(BTC, 100_500)),
        // After publication, A buys 1 BTC at 100000: 100100, 99900 and 101000.
        (a1, Trade(BTC, A, Side::Buy, "1", 100_000)),
        (a1 + 5 * SECOND, Price(BTC, 100_100)),
        (a1 + HOUR, Price(BTC, 99_900)),
        (a1 + DAY, Price(BTC, 101_000)),
        // B sells 1 BTC at 100000: 100100, 99900 and 101000.
        (a2, Trade(BTC, B, Side::Sell, "1", 100_000)),
        (a2 + 5 * SECOND, Price(BTC, 100_100)),
        (a2 + HOUR, Price(BTC, 99_900)),
        (a2 + DAY, Price(BTC, 101_000)),
        // A sells half a BTC of its first back at 100000, which closes part of its position: 100000 at
        // 5 s and 1 h, 101000 at 1 d.
        (a3, Trade(BTC, A, Side::Sell, "0.5", 100_000)),
        (a3 + 5 * SECOND, Price(BTC, 100_000)),
        (a3 + HOUR, Price(BTC, 100_000)),
        (a3 + DAY, Price(BTC, 101_000)),
        // B buys 10 ETH at 2000: 2020, 2000 and 1980.
        (a4, Trade(ETH, B, Side::Buy, "10", 2_000)),
        (a4 + 5 * SECOND, Price(ETH, 2_020)),
        (a4 + HOUR, Price(ETH, 2_000)),
        (a4 + DAY, Price(ETH, 1_980)),
    ];
    apply_steps(&mut s, steps);
    s
}

pub(super) fn bps(values: [&str; 3]) -> [String; 3] {
    values.map(str::to_owned)
}
