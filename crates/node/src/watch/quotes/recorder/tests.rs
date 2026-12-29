//! The recorder against a loopback venue: the mids it records and when, the series it declares, the connections it
//! leaves unopened, and the listings its engine takes.

use std::path::Path;
use std::time::{Duration, Instant};

use alloy::primitives::Address;
use engine_core::command::Command;
use engine_core::fixed::Fixed;
use engine_core::market::MarketSpec;
use engine_core::price::SourceQuote;
use tokio::sync::{mpsc, oneshot};

use super::*;
use crate::clock::now_ms;
use crate::clock::test_clock::TestClock;
use crate::config::VenuesSection;
use crate::feeds::tests::fake::{WAIT, accept, kraken_book, listen, stream};
use crate::feeds::tests::rwa_support::contract;
use crate::sequencer::{QuoteOrigin, Request};
use crate::test_support::{Alert, capture_field, dev_config, scratch_dir};
use crate::vote::sources::Window;

fn series(source: &str) -> SeriesKey {
    SeriesKey { source: source.into(), market: 1, contract: None }
}

fn mid(text: &str) -> Fixed {
    text.parse().unwrap()
}

/// Venue connections to `url` for Kraken, and, when `keyed` is not given, a Massive one whose key the test never gives.
fn venues(url: &str) -> VenuesSection {
    toml::from_str(&format!(
        "timeout = '5s'\nreconnect_min = '40ms'\nreconnect_max = '200ms'\nstale_after = '3s'\n\
         min_quote_spacing = '1s'\nping_interval = '1s'\nmax_delay = '3s'\n\
         [[connections]]\nvenue = 'kraken'\nurl = {url:?}\nsymbols = [{{ market = 1, symbol = 'BTC/USD' }}]\n\
         [[connections]]\nvenue = 'massive'\nurl = 'wss://socket.massive.com/forex'\napi_key_secret = 'massive_key'\n\
         symbols = [{{ market = 1, symbol = 'C:EURUSD' }}]"
    ))
    .unwrap()
}

fn record() -> Arc<Mutex<Record>> {
    Arc::new(Mutex::new(Record::new(3_600_000)))
}

/// The next logged line `wanted` accepts, failing the test after `WAIT`.
async fn next_line(logged: &mut mpsc::UnboundedReceiver<Alert>, wanted: impl Fn(&Alert) -> bool) -> Alert {
    let found = async {
        loop {
            let line = logged.recv().await.expect("the log capture ended");
            if wanted(&line) {
                return line;
            }
        }
    };
    tokio::time::timeout(WAIT, found).await.expect("no such line in time")
}

/// A venue's book at the clock's time is recorded at that time, the series is declared, and a connection that needs a
/// key the watcher was not given is left unopened with its series undeclared.
#[tokio::test]
async fn a_connection_records_each_book_by_its_venue_time_and_one_without_a_key_stays_closed() {
    let (listener, url) = listen().await;
    let clock: Arc<dyn Clock> = Arc::new(TestClock::at(now_ms()));
    let (record, markets) = (record(), dev_config().genesis.markets);
    let recorder = Recorder::open(venues(&url), markets, &Delivered::default(), record.clone(), clock.clone()).unwrap();
    assert_eq!(recorder.unopened().len(), 1);
    assert!(recorder.unopened()[0].starts_with("massive "), "{:?}", recorder.unopened());
    {
        let record = record.lock().unwrap();
        assert!(record.records(&series("kraken")));
        assert!(!record.records(&series("massive")));
    }
    let (ws, _) = accept(&listener).await;
    let ts = clock.now_ms();
    let book = kraken_book("BTC/USD", "200", "201", ts);
    let _venue = stream(ws, move || vec![book.clone()]);
    let seen = async {
        loop {
            let at = record.lock().unwrap().seen(&series("kraken"), Window { from: ts - 1_000, to: ts + 1_000 }, ts);
            if let Some(seen) = at {
                return seen;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let seen = tokio::time::timeout(WAIT, seen).await.expect("the book was recorded in time");
    assert_eq!(seen.at, Some(mid("200.5")));
    assert_eq!((seen.lo, seen.hi), (mid("200.5"), mid("200.5")));
    assert_eq!(record.lock().unwrap().latest(&series("kraken")), Some(ts.div_euclid(1_000) * 1_000 + 999));
    assert!(recorder.running());
}

/// The private engine lists a futures market at the watcher's start on the last contract that has rolled, and refuses
/// a later relisting from the copy that drops that contract, so its listing never names the contract the trading
/// server went on to price from. The recorder's feeds send that contract's books all the same, and the record holds
/// them after the feed has found the contract unnamed.
#[tokio::test]
async fn a_contract_only_a_refused_relisting_names_is_still_recorded() {
    let (_guard, mut logged) = capture_field("market");
    let (listener, url) = listen().await;
    let (now, day) = (now_ms(), 86_400_000);
    let btc = dev_config().genesis.markets.into_iter().find(|market| market.id == 1).unwrap();
    let listing = |contracts| MarketSpec { contracts, ..btc.clone() };
    let genesis = listing(vec![contract("F1", now - 2 * day), contract("F2", now - day)]);
    let section: VenuesSection = toml::from_str(&format!(
        "timeout = '5s'\nreconnect_min = '40ms'\nreconnect_max = '200ms'\nstale_after = '3s'\n\
         min_quote_spacing = '1s'\nping_interval = '1s'\nmax_delay = '3s'\n\
         [[connections]]\nvenue = 'kraken'\nurl = {url:?}\n\
         symbols = [{{ market = 1, symbol = 'BTC/USD', contract = 'F4' }}]"
    ))
    .unwrap();
    let (record, clock) = (record(), Arc::new(crate::clock::SystemClock) as Arc<dyn Clock>);
    let recorder = Recorder::open(section, vec![genesis], &Delivered::default(), record.clone(), clock).unwrap();
    recorder.listed(listing(vec![contract("F3", now - day / 2), contract("F4", now + day)]));
    let refused = next_line(&mut logged, |line| line.get("reason").is_some_and(|reason| reason.contains("F2"))).await;
    assert!(refused["reason"].contains("is not listed") && refused["market"] == "1", "{refused:?}");

    let (ws, _) = accept(&listener).await;
    let _venue = stream(ws, || vec![kraken_book("BTC/USD", "200", "201", now_ms())]);
    // The feed holds the contract unnamed, as the node's would, whether it logs that at debug or alerts it.
    let held_back =
        |line: &Alert| line.get("reason").or(line.get("alert")).is_some_and(|it| it == "venue_contract_unlisted");
    next_line(&mut logged, held_back).await;
    let after = now_ms() + 100;
    let unnamed = SeriesKey { contract: Some("F4".into()), ..series("kraken") };
    let recorded = async {
        while record.lock().unwrap().seen(&unnamed, Window { from: after, to: after + 60_000 }, after).is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(WAIT, recorded).await.expect("the unnamed contract's books were recorded");
    assert!(recorder.running());
}

/// The connections that open are those whose keys the section gives, and a start where none can is refused with the
/// connections it left closed named.
#[tokio::test]
async fn a_start_where_no_connection_can_open_is_refused() {
    let clock: Arc<dyn Clock> = Arc::new(TestClock::at(now_ms()));
    let mut keyed = venues("wss://ws.kraken.com/v2");
    keyed.connections.remove(0);
    let mut section = section(Path::new("unused"));
    assert!(opening(&section, &keyed).is_empty());
    let refused = Recorder::open(keyed, Vec::new(), &Delivered::default(), record(), clock)
        .err()
        .map(|e| format!("{e:#}"))
        .expect("refused");
    assert!(refused.contains("no connection") && refused.contains("massive wss://socket.massive.com"), "{refused}");
    section.keys.insert("massive_key".into(), "massive".into());
    assert_eq!(opening(&section, &venues("wss://ws.kraken.com/v2")), ["kraken", "massive"]);
}

/// A key the watcher is given, trimmed, opens the connection that names it; a name that is no secret name is refused
/// without quoting a value.
#[test]
fn key_files_become_the_delivered_secrets_the_connections_name() {
    let dir = scratch_dir("recorder-keys");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("massive"), "  s3cret-value\n").unwrap();
    let mut section = section(&dir.join("node.toml"));
    section.keys.insert("massive_key".into(), dir.join("massive"));
    let delivered = config::delivered(&section).unwrap();
    let conn = venues("wss://ws.kraken.com/v2").connections.remove(1);
    assert!(!delivered.withholds(&conn));
    assert!(Delivered::default().withholds(&conn));
    section.keys.insert("Not A Name".into(), dir.join("massive"));
    let refused = format!("{:#}", config::delivered(&section).err().expect("refused"));
    assert!(!refused.contains("s3cret"), "{refused}");
}

fn section(node_config: &Path) -> QuotesSection {
    QuotesSection {
        price_vote: Address::repeat_byte(1),
        node_config: node_config.to_path_buf(),
        keys: Default::default(),
        sources: Default::default(),
        retention: Duration::from_secs(3_600),
        challenger: None,
    }
}

/// The node config's venues and genesis markets are read without the rest of the file, and a config with no
/// `[genesis]` lists nothing.
#[test]
fn the_node_config_gives_its_venues_and_genesis_markets_and_nothing_else() {
    let dev = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/dev.toml");
    let (venues, markets) = config::read_node_config(&dev).unwrap();
    assert!(!venues.connections.is_empty());
    assert!(markets.iter().any(|market| market.id == 1));
    let dir = scratch_dir("recorder-config");
    std::fs::create_dir_all(&dir).unwrap();
    let bare = dir.join("bare.toml");
    std::fs::write(
        &bare,
        "[feeds]\nprovider = 'venues'\ninterval = '1s'\n[feeds.venues]\ntimeout = '5s'\nreconnect_min = '1s'\n\
         reconnect_max = '5s'\nstale_after = '3s'\nmin_quote_spacing = '1s'\nping_interval = '1s'\nmax_delay = '3s'\n\
         [[feeds.venues.connections]]\nvenue = 'kraken'\nurl = 'wss://ws.kraken.com/v2'\n\
         symbols = [{ market = 1, symbol = 'BTC/USD' }]\n",
    )
    .unwrap();
    let (venues, markets) = config::read_node_config(&bare).unwrap();
    assert_eq!((venues.connections.len(), markets.len()), (1, 0));
}

/// The sequencer's engine lists the market a listing names, with no sources, and records a quote it is too late to
/// apply.
#[tokio::test]
async fn the_recording_engine_takes_a_listing_and_records_a_late_quote() {
    let market: MarketSpec = dev_config().genesis.markets.into_iter().find(|market| market.id == 1).unwrap();
    let (record, clock) = (record(), Arc::new(TestClock::at(now_ms())) as Arc<dyn Clock>);
    let (tx, requests) = mpsc::channel(8);
    let (listings_tx, listings) = mpsc::unbounded_channel();
    tokio::spawn(Sequencer::new(Vec::new(), record.clone(), clock).run(requests, listings));
    let listed = |tx: &mpsc::Sender<Request>| {
        let tx = tx.clone();
        async move {
            let (answer, answered) = oneshot::channel();
            let query = Box::new(move |engine: &engine_core::Engine| {
                let _ = answer.send(engine.markets().get(&1).map(|m| m.spec.sources.len()));
            });
            tx.send(Request::Query(query)).await.unwrap();
            answered.await.unwrap()
        }
    };
    assert_eq!(listed(&tx).await, None);
    listings_tx.send(market).unwrap();
    // The listing and the query reach the engine's task on two channels, in either order.
    let mut taken = None;
    for _ in 0..100 {
        taken = listed(&tx).await;
        if taken.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(taken, Some(0));
    let quote = SourceQuote { source: "kraken".into(), mid: mid("5"), ts: 42_000, contract: None };
    let origin = QuoteOrigin { feed: "kraken".into(), venue: "kraken", symbol: "BTC/USD".into() };
    let late = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
    let cmd = Command::Prices { market: 1, quotes: vec![quote] };
    tx.send(Request::Quote { cmd, not_after: late, received: Instant::now(), origin }).await.unwrap();
    assert_eq!(listed(&tx).await, Some(0), "the requests are answered in order");
    assert_eq!(record.lock().unwrap().latest(&series("kraken")), Some(42_999));
}
