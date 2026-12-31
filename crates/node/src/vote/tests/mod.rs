//! The voter's tests: its config (`config`), the judgement and the commitment (`judge`), the copy's reads and the
//! catalog (`copy`), each venue's history against a loopback stand-in (`sources`), the decision (`decide`), and the
//! loop against a fake vote contract (`voter`, how it ends challenges, `ending`, when it stops following one, `retire`,
//! an abstention, `abstain`, the checked copy it reads, `copies`, a call another caller landed first, `rivals`, what it
//! keeps across a restart, `restarts`, and what a refusal means, `refusals`).
//! The helpers here write a copy of the log and a node config's venues, and serve stand-ins.

use std::path::{Path, PathBuf};
use std::time::Duration;

use alloy::primitives::{Address, U256};
use engine_core::Fixed;
use engine_core::command::{AdminCommand, Command, Sequenced};
use engine_core::event::Event;
use engine_core::price::SourceQuote;
use engine_core::session::Schedule;
use engine_core::types::{AssetClass, MarketId};

use crate::config::OutboxSection;
use crate::log::{CommandEntry, LogEntry, segment_name};
use crate::test_support::scratch_dir;
use crate::vote::config::{PublicSource, SourcesSection, VoterSection};

mod abstain;
mod config;
mod copies;
mod copy;
mod decide;
mod ending;
mod fake;
mod judge;
mod refusals;
mod restarts;
mod retire;
mod rivals;
pub(crate) mod sources;
mod voter;

/// The quote time the tests judge: 2026-12-17 14:30:00 UTC.
pub(crate) const TS: i64 = 1_797_517_800_000;
/// The market the tests list as crypto, and one they list as FX.
pub(crate) const BTC: MarketId = 1;
pub(crate) const EUR: MarketId = 10;

pub(crate) fn fixed(text: &str) -> Fixed {
    text.parse().unwrap()
}

/// A command entry at `seq` with `events`.
pub(crate) fn entry(seq: u64, cmd: Command, events: Vec<Event>) -> LogEntry {
    LogEntry::Command(CommandEntry { sequenced: Sequenced { seq, ts: TS, cmd }, events: Some(events), seal: None })
}

/// The genesis listing of `market` as `class`, applied.
pub(crate) fn listing(seq: u64, market: MarketId, class: AssetClass) -> LogEntry {
    let spec = crate::common::market(market, &format!("M{market}"), class, Schedule::AlwaysOpen, 1_000);
    entry(seq, Command::Admin(AdminCommand::UpsertMarket(spec)), vec![Event::AdminApplied])
}

/// A `Prices` command at `seq` for `market` holding `quotes` of `(source, mid, ts, contract)`.
pub(crate) fn prices(seq: u64, market: MarketId, quotes: &[(&str, &str, i64, Option<&str>)]) -> LogEntry {
    let quotes = quotes
        .iter()
        .map(|(source, mid, ts, contract)| SourceQuote {
            source: (*source).to_owned(),
            mid: fixed(mid),
            ts: *ts,
            contract: contract.map(str::to_owned),
        })
        .collect();
    entry(seq, Command::Prices { market, quotes }, Vec::new())
}

/// Writes `entries` as the segment of `dir` whose first command is `first`, each a line.
pub(crate) fn write_segment(dir: &Path, first: u64, entries: &[LogEntry]) {
    std::fs::create_dir_all(dir).unwrap();
    let text: String = entries.iter().map(|entry| serde_json::to_string(entry).unwrap() + "\n").collect();
    std::fs::write(dir.join(segment_name(first)), text).unwrap();
}

/// A fresh data directory named `name`, its copy holding BTC's and EUR-USD's listings at seqs 1 and 2 and the quotes
/// of `prices` from seq 3, checked.
pub(super) fn data_dir(name: &str, prices: Vec<LogEntry>) -> PathBuf {
    let dir = scratch_dir(name);
    let mut entries = vec![listing(1, BTC, AssetClass::Crypto), listing(2, EUR, AssetClass::Fx)];
    entries.extend(prices);
    write_segment(&dir.join("copy"), 1, &entries);
    mark_checked(&dir.join("copy"));
    dir
}

/// Marks the copy in `dir` checked, as the watcher does once every byte of it has replayed, writing the mark afresh.
pub(crate) fn mark_checked(dir: &Path) {
    std::fs::File::create(dir.join(crate::standby::backfill::CHECKED)).unwrap();
}

/// The challenges the store in `<dir>/vote` follows, of the fake vote.
pub(super) fn tracked(dir: &Path) -> Vec<u64> {
    let store = crate::vote::store::Store::open(&dir.join("vote")).unwrap();
    store.state(fake::deployment()).unwrap().tracked.into_iter().collect()
}

/// A node config whose `[feeds]` names Coinbase and Kraken for BTC, and Massive's forex for EUR-USD, in `dir`.
pub(crate) fn node_config(dir: &Path) -> PathBuf {
    let path = dir.join("node.toml");
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        &path,
        r#"
[node]
ignored = "the voter reads only [feeds]"

[feeds]
provider = "venues"
interval = "1s"

[feeds.venues]
timeout = "10s"
reconnect_min = "1s"
reconnect_max = "30s"
stale_after = "5s"
min_quote_spacing = "50ms"
ping_interval = "1s"
max_delay = "3s"

[[feeds.venues.connections]]
venue = "coinbase"
url = "wss://advanced-trade-ws.coinbase.com"
symbols = [{ market = 1, symbol = "BTC-USD" }]

[[feeds.venues.connections]]
venue = "kraken"
url = "wss://ws.kraken.com/v2"
symbols = [{ market = 1, symbol = "BTC/USD" }]

[[feeds.venues.connections]]
venue = "massive"
url = "wss://socket.massive.com/forex"
api_key_env = "MASSIVE_KEY"
symbols = [{ market = 10, symbol = "EUR-USD" }]

[[feeds.venues.connections]]
venue = "bitstamp"
url = "wss://ws.bitstamp.net"
symbols = [{ market = 1, symbol = "btcusd" }]
"#,
    )
    .unwrap();
    path
}

/// A voter section for `contract` over the data directory `dir`, reading Coinbase at `coinbase`.
pub(super) fn section(dir: &Path, contract: Address, coinbase: &str) -> VoterSection {
    std::fs::write(dir.join("vote.key"), format!("0x{}", "42".repeat(32))).unwrap();
    VoterSection {
        contract,
        key_file: dir.join("vote.key"),
        node_config: node_config(dir),
        sources: SourcesSection {
            coinbase: Some(PublicSource { base_url: coinbase.to_owned() }),
            ..SourcesSection::default()
        },
        poll_interval: Duration::from_secs(1),
        min_balance: U256::from(10),
        outbox: OutboxSection {
            dir: dir.join("vote-alerts"),
            max_pages: 16,
            max_bytes: 1 << 20,
            max_age: Duration::from_secs(60),
        },
        metrics: None,
    }
}

/// Serves `app` on a loopback port and returns its origin.
pub(super) async fn serve(app: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}
