//! These tests run the recorder against a loopback venue. They check the mids that it records and when, the series that
//! it declares, and the connections that it leaves unopened. They also check the listings that its engine accepts. The
//! tests of a rejected relisting and of a rolled-off front are in `listings`.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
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
use crate::sequencer::{QuoteOrigin, Request};
use crate::test_support::{Alert, dev_config, scratch_dir};
use crate::vote::sources::Window;

fn series(source: &str) -> SeriesKey {
    SeriesKey { source: source.into(), market: 1, contract: None }
}

fn mid(text: &str) -> Fixed {
    text.parse().unwrap()
}

/// Returns two venue connections. One is to `url` for Kraken. The other is for Massive, whose key the test never gives.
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

/// Returns the next logged line that `wanted` accepts. Fails the test after `WAIT`.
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

/// A venue's book at the clock's time is recorded at that time, and its series is declared. A connection that needs a
/// key the watcher was not given is left unopened, with its series undeclared.
#[tokio::test]
async fn a_connection_records_each_book_by_its_venue_time_and_one_without_a_key_stays_closed() {
    let (listener, url) = listen().await;
    let clock: Arc<dyn Clock> = Arc::new(TestClock::at(now_ms()));
    let (record, markets) = (record(), dev_config().genesis.markets);
    let recorder = Recorder::open(venues(&url), markets, &Keys::default(), record.clone(), clock.clone()).unwrap();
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

/// A venue whose book stands sends the book once. The connection sends it again at each answered ping, timestamped at
/// the ping, for `MAX_BOOK_SILENCE` (5 s) after it was read (`feeds::venue::standing`). The record stores each of those
/// books. A window that starts within that span after the venue sent the book therefore still holds the book. That is
/// so although the record counts no book read before a window.
#[tokio::test]
async fn a_quiet_venues_book_reaches_a_window_within_the_re_dating_span() {
    let (listener, url) = listen().await;
    let clock: Arc<dyn Clock> = Arc::new(crate::clock::SystemClock);
    let (record, markets) = (record(), dev_config().genesis.markets);
    let recorder = Recorder::open(venues(&url), markets, &Keys::default(), record.clone(), clock).unwrap();
    let (ws, _) = accept(&listener).await;
    let read = now_ms();
    let (book, sent) = (kraken_book("BTC/USD", "200", "201", read), AtomicBool::new(false));
    let heartbeat = r#"{"channel":"heartbeat"}"#.to_owned();
    let _venue =
        stream(ws, move || vec![if sent.swap(true, Ordering::SeqCst) { heartbeat.clone() } else { book.clone() }]);
    let window = Window { from: read + 1_500, to: read + 4_000 };
    let seen = async {
        loop {
            if let Some(seen) = record.lock().unwrap().seen(&series("kraken"), window, window.from) {
                return seen;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let seen = tokio::time::timeout(WAIT, seen).await.expect("the standing book reached the window");
    assert_eq!((seen.lo, seen.hi), (mid("200.5"), mid("200.5")));
    assert!(recorder.running());
}

/// The connections that open are those whose keys the section gives. A start at which none can open is rejected, and
/// the error names the connections that it left closed.
#[tokio::test]
async fn a_start_where_no_connection_can_open_is_refused() {
    let clock: Arc<dyn Clock> = Arc::new(TestClock::at(now_ms()));
    let mut keyed = venues("wss://ws.kraken.com/v2");
    keyed.connections.remove(0);
    let mut section = section(Path::new("unused"));
    assert!(opening(&section, &keyed).is_empty());
    let refused = Recorder::open(keyed, Vec::new(), &Keys::default(), record(), clock)
        .err()
        .map(|e| format!("{e:#}"))
        .expect("refused");
    assert!(refused.contains("no connection") && refused.contains("massive wss://socket.massive.com"), "{refused}");
    section.keys.insert("massive_key".into(), "massive".into());
    assert_eq!(opening(&section, &venues("wss://ws.kraken.com/v2")), ["kraken", "massive"]);
}

/// A key that the watcher is given opens the connection that names it, after trimming. A name that is neither a secret
/// name nor a variable's name is rejected without quoting a value.
#[test]
fn key_files_become_the_delivered_secrets_the_connections_name() {
    let dir = scratch_dir("recorder-keys");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("massive"), "  s3cret-value\n").unwrap();
    let mut section = section(&dir.join("node.toml"));
    section.keys.insert("massive_key".into(), dir.join("massive"));
    let keys = config::keys(&section).unwrap();
    let conn = venues("wss://ws.kraken.com/v2").connections.remove(1);
    assert!(!keys.delivered.withholds(&conn));
    assert!(Keys::default().delivered.withholds(&conn));
    section.keys.insert("Not A Name".into(), dir.join("massive"));
    let refused = format!("{:#}", config::keys(&section).err().expect("refused"));
    assert!(!refused.contains("s3cret"), "{refused}");
}

/// A connection that names environment variables for its keys opens only with key files under those variables' names.
/// The watcher reads no key from its own environment, so a variable that its environment holds opens nothing.
#[test]
fn a_key_a_connection_names_by_variable_comes_only_from_the_watchers_key_files() {
    let dir = scratch_dir("recorder-variable-keys");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("massive"), "massive-key\n").unwrap();
    std::fs::write(dir.join("id"), "alpaca-id").unwrap();
    // `PATH` and `HOME` are set in any environment that the tests run in, in the same way as a trading server's vendor
    // keys may be set.
    let venues: VenuesSection = toml::from_str(
        "timeout = '5s'\nreconnect_min = '40ms'\nreconnect_max = '200ms'\nstale_after = '3s'\n\
         min_quote_spacing = '1s'\nping_interval = '1s'\nmax_delay = '3s'\n\
         [[connections]]\nvenue = 'massive'\nurl = 'wss://socket.massive.com/forex'\napi_key_env = 'PATH'\n\
         symbols = [{ market = 1, symbol = 'C:EURUSD' }]\n\
         [[connections]]\nvenue = 'alpaca'\nurl = 'wss://stream.data.alpaca.markets/v2/sip'\n\
         key_pair = { key_id_env = 'HOME', secret_key_env = 'PATH' }\nsymbols = [{ market = 1, symbol = 'AAPL' }]",
    )
    .unwrap();
    let (tls, timeout) = (crate::feeds::venue::tls_config().unwrap(), Duration::from_secs(5));
    let mut section = section(&dir.join("node.toml"));
    assert!(opening(&section, &venues).is_empty(), "nothing opens on the environment's variables");
    let keys = config::keys(&section).unwrap();
    assert!(venues.connections.iter().all(|conn| credentials(conn, &keys, &tls, timeout).is_err()));
    section.keys.insert("PATH".into(), dir.join("massive"));
    assert_eq!(opening(&section, &venues), ["massive"], "the key pair lacks its key ID");
    section.keys.insert("HOME".into(), dir.join("id"));
    assert_eq!(opening(&section, &venues), ["massive", "alpaca"]);
    let keys = config::keys(&section).unwrap();
    match credentials(&venues.connections[0], &keys, &tls, timeout).unwrap() {
        Credentials::ApiKey(key) => assert_eq!(key.expose(), "massive-key", "the key file's, not the environment's"),
        _ => panic!("an API key"),
    }
    match credentials(&venues.connections[1], &keys, &tls, timeout).unwrap() {
        Credentials::KeyPair { key_id, .. } => assert_eq!(key_id.expose(), "alpaca-id"),
        _ => panic!("a key pair"),
    }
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

/// The node config's venues and genesis markets are read without the rest of the file. A config with no `[genesis]`
/// lists no market.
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

/// The sequencer's engine lists the market that a listing names, with no sources. It records a quote that is too late
/// for the engine to apply.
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

mod listings;
