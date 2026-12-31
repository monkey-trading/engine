//! These tests check that the private engine's listings follow the trading server's.
//!
//! Each of these events has every market listed afresh from its newest spec:
//!
//! - a relisting that the engine rejects;
//! - a relisting that leaves a futures market on a contract that has rolled off;
//! - a roll time that passes with no gap measured.
//!
//! The tests check that the contract the trading server prices from is then expected to quote, and that the one that
//! rolled off is not. They also check that the books of the hours that a relisting adds are recorded.

use std::sync::atomic::{AtomicBool, Ordering};

use engine_core::futures::FuturesContract;
use engine_core::session::Schedule;
use engine_core::types::Millis;

use super::*;
use crate::feeds::tests::rwa_support::{around_the_clock, contract};
use crate::test_support::capture_field;
use crate::watch::quotes::recorder::sequencer::FRONT_CHECK;

const HOUR: Millis = 3_600_000;
const DAY: Millis = 24 * HOUR;
/// How long the test connections wait for a fresh quote before a symbol counts as silent.
const TIMEOUT: Duration = Duration::from_millis(500);
/// A Kraken message that keeps a connection's read deadline and carries no book.
const HEARTBEAT: &str = r#"{"channel":"heartbeat"}"#;

/// A rejected relisting has the market listed afresh from it. The contract that it names, which the trading server
/// prices from, is expected to quote. That contract therefore goes silent once its books stop. The contract that the
/// engine started on, which the node config still names, is not expected to quote. Across several silence windows,
/// that contract raises nothing, and the connection stays.
#[tokio::test]
async fn a_refused_relisting_lists_its_market_afresh_so_the_live_contract_is_expected_and_the_old_front_is_not() {
    let (_guard, mut logged) = capture_field("market");
    let (listener, url) = listen().await;
    let now = now_ms();
    let genesis = futures(vec![contract("F1", now - 4 * DAY), contract("F2", now - 3 * DAY)], Schedule::AlwaysOpen);
    let relisting = futures(vec![contract("F3", now - 2 * DAY), contract("F4", now - DAY)], Schedule::AlwaysOpen);
    let symbols = [("BTC/USD", "F4"), ("ETH/USD", "F2")];
    let (recorder, record) = relisted(&url, &symbols, (genesis, relisting), &mut logged).await;

    let (ws, _) = accept(&listener).await;
    let quoting = Arc::new(AtomicBool::new(true));
    let books = quoting.clone();
    let _venue = stream(ws, move || {
        let quoting = books.load(Ordering::SeqCst);
        vec![if quoting { kraken_book("BTC/USD", "200", "201", now_ms()) } else { HEARTBEAT.to_owned() }]
    });
    let since = now_ms();
    tokio::time::sleep(TIMEOUT * 4).await;
    // The window is the last whole second of the four silence windows, which has already passed. The record stores a
    // repeated mid once a second.
    let window = Millis::try_from(TIMEOUT.as_millis()).unwrap();
    let last = Window { from: since + 4 * window - 1_100, to: since + 4 * window - 50 };
    assert!(recorded_in(&record, "F4", last), "the live contract's books were not recorded throughout");
    let alerts: Vec<Alert> =
        std::iter::from_fn(|| logged.try_recv().ok()).filter(|l| l.contains_key("alert")).collect();
    assert!(alerts.is_empty(), "{alerts:?}");
    let reconnected = tokio::time::timeout(Duration::from_millis(50), listener.accept()).await;
    assert!(reconnected.is_err(), "the connection was replaced");

    // The venue goes quiet. Its last book is sent again on each answered ping for five seconds
    // (`feeds::venue::standing`). The symbol therefore goes silent one silence window after that.
    quoting.store(false, Ordering::SeqCst);
    let silent = async {
        loop {
            let line = logged.recv().await.expect("the log capture ended");
            if line.get("alert").is_some_and(|alert| alert == "venue_symbol_silent") {
                return line;
            }
        }
    };
    let silent = tokio::time::timeout(Duration::from_secs(15), silent).await.expect("the live contract went silent");
    assert_eq!(silent["symbol"], "BTC/USD");
    assert!(recorder.running());
}

/// A rejected relisting that opens hours in which its market was closed has the market listed afresh with those hours.
/// The books that the connection reads in those hours therefore go to the record.
#[tokio::test]
async fn a_refused_relisting_that_opens_its_market_has_the_books_of_the_hours_it_adds_recorded() {
    let (_guard, mut logged) = capture_field("market");
    let (listener, url) = listen().await;
    let now = now_ms();
    let closed = around_the_clock(Some((now - HOUR, now + HOUR)));
    let genesis = futures(vec![contract("F1", now - 4 * DAY), contract("F2", now - 3 * DAY)], closed);
    let open = around_the_clock(None);
    let relisting = futures(vec![contract("F3", now - 2 * DAY), contract("F4", now - DAY)], open);
    let (recorder, record) = relisted(&url, &[("BTC/USD", "F4")], (genesis, relisting), &mut logged).await;

    let (ws, _) = accept(&listener).await;
    let _venue = stream(ws, || vec![kraken_book("BTC/USD", "200", "201", now_ms())]);
    // A second later, the connection has read the engine's hours many times over.
    let after = now_ms() + 1_000;
    let recorded = async {
        while !recorded_in(&record, "F4", Window { from: after, to: after + 60_000 }) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(WAIT, recorded).await.expect("the books of the added hours were recorded");
    assert!(recorder.running());
}

/// A relisting that the engine accepts, but that leaves the market on its contract while the next contract has rolled
/// in, has the market listed afresh on that next contract. The engine, with no gap measured between the two contracts,
/// would never roll by itself.
#[tokio::test]
async fn an_accepted_relisting_that_leaves_a_rolled_off_front_lists_its_market_afresh() {
    let now = now_ms();
    let genesis = futures(vec![contract("F1", now - 3 * DAY), contract("F2", now - 2 * DAY)], Schedule::AlwaysOpen);
    let (tx, listings) = sequencer(genesis, Arc::new(TestClock::at(now)));
    assert_eq!(front(&tx).await.as_deref(), Some("F2"));
    let contracts = vec![contract("F2", now - 2 * DAY), contract("F3", now - DAY), contract("F4", now + DAY)];
    listings.send(futures(contracts, Schedule::AlwaysOpen)).unwrap();
    assert_eq!(front_becomes(&tx, "F3").await, "F3");
}

/// A roll time that passes while the engine has measured no gap to roll on has the market listed afresh on the contract
/// that rolled in, at the next check.
#[tokio::test(start_paused = true)]
async fn a_roll_time_passing_with_no_gap_measured_lists_its_market_afresh_at_the_next_check() {
    let now = now_ms();
    let clock = Arc::new(TestClock::at(now));
    let genesis = futures(vec![contract("F1", now - DAY), contract("F2", now + 30_000)], Schedule::AlwaysOpen);
    let (tx, _listings) = sequencer(genesis, clock.clone());
    assert_eq!(front(&tx).await.as_deref(), Some("F1"));
    clock.advance(Duration::from_secs(60));
    tokio::time::advance(FRONT_CHECK).await;
    assert_eq!(front_becomes(&tx, "F2").await, "F2");
}

// ── Helpers ──

/// Returns BTC-USD as the dev genesis lists it, priced from `contracts` under `schedule`.
fn futures(contracts: Vec<FuturesContract>, schedule: Schedule) -> MarketSpec {
    let btc = dev_config().genesis.markets.into_iter().find(|market| market.id == 1).unwrap();
    MarketSpec { contracts, schedule, ..btc }
}

/// Returns a recorder with one Kraken connection to `url`, once its engine has listed every market afresh, as `logged`
/// shows. The connection's `symbols`, each a symbol and its contract, quote BTC-USD. The engine lists `genesis` and
/// then `relisting`, which it rejects.
async fn relisted(
    url: &str,
    symbols: &[(&str, &str)],
    (genesis, relisting): (MarketSpec, MarketSpec),
    logged: &mut mpsc::UnboundedReceiver<Alert>,
) -> (Recorder, Arc<Mutex<Record>>) {
    let symbols: Vec<String> = symbols
        .iter()
        .map(|(symbol, contract)| format!("{{ market = 1, symbol = '{symbol}', contract = '{contract}' }}"))
        .collect();
    let section: VenuesSection = toml::from_str(&format!(
        "timeout = '{}ms'\nreconnect_min = '40ms'\nreconnect_max = '200ms'\nstale_after = '3s'\n\
         min_quote_spacing = '1s'\nping_interval = '1s'\nmax_delay = '3s'\n\
         [[connections]]\nvenue = 'kraken'\nurl = {url:?}\nsymbols = [{}]",
        TIMEOUT.as_millis(),
        symbols.join(", ")
    ))
    .unwrap();
    let (record, clock) = (record(), Arc::new(crate::clock::SystemClock) as Arc<dyn Clock>);
    let recorder = Recorder::open(section, vec![genesis], &Keys::default(), record.clone(), clock).unwrap();
    recorder.listed(relisting);
    let afresh =
        |line: &Alert| line.get("message").is_some_and(|message| message.contains("lists every market afresh"));
    let line = next_line(logged, afresh).await;
    assert!(line["reason"].contains("F2") && line["reason"].contains("is not listed"), "{line:?}");
    (recorder, record)
}

/// Returns whether `record` holds a book of Kraken's `contract` of BTC-USD read within `window`.
fn recorded_in(record: &Mutex<Record>, contract: &str, window: Window) -> bool {
    let key = SeriesKey { contract: Some(contract.into()), ..series("kraken") };
    record.lock().unwrap().seen(&key, window, window.from).is_some()
}

/// Starts a recording sequencer that lists `genesis` on `clock`. Returns the senders of its requests and of its
/// listings.
fn sequencer(genesis: MarketSpec, clock: Arc<dyn Clock>) -> (mpsc::Sender<Request>, mpsc::UnboundedSender<MarketSpec>) {
    let (tx, requests) = mpsc::channel(8);
    let (listings_tx, listings) = mpsc::unbounded_channel();
    tokio::spawn(Sequencer::new(vec![genesis], record(), clock).run(requests, listings));
    (tx, listings_tx)
}

/// Returns the contract that the engine prices BTC-USD from.
async fn front(tx: &mpsc::Sender<Request>) -> Option<String> {
    let (answer, answered) = oneshot::channel();
    let query = Box::new(move |engine: &engine_core::Engine| {
        let futures = engine.markets().get(&1).and_then(|market| market.futures.as_ref());
        let _ = answer.send(futures.map(|futures| futures.contract.clone()));
    });
    tx.send(Request::Query(query)).await.unwrap();
    answered.await.unwrap()
}

/// Returns the contract that the engine prices BTC-USD from, once it is `wanted`. Returns the last answer when a
/// hundred asks pass without it.
async fn front_becomes(tx: &mpsc::Sender<Request>, wanted: &str) -> String {
    let mut last = None;
    for _ in 0..100 {
        last = front(tx).await;
        if last.as_deref() == Some(wanted) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    last.unwrap_or_default()
}
