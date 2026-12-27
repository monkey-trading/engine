//! The decision: the quote the log must hold, as the log spells it, the market's class, the source's product, each
//! fallback to an inconclusive answer, an abstention where only this voter cannot read the venue, a source that fails,
//! tried again until the commit window nears its end, and no history read before the reference window is complete.

use std::sync::{Arc, Mutex};

use axum::Json;
use axum::routing::get;
use engine_core::types::AssetClass;
use serde_json::{Value, json};

use crate::config::Venue;
use crate::log::LogEntry;
use crate::vote::chain::{Answer, Rules};
use crate::vote::config::{PublicSource, SourcesSection, load_venues};
use crate::vote::copy::{Catalog, Held, held_at};
use crate::vote::decide::{Decision, Inputs, Named, PUBLICATION_MARGIN_MS, decide, held};
use crate::vote::sources::{Feed, Kind, Product, Sources, product_of};
use crate::vote::tests::{BTC, EUR, TS, data_dir, fixed, node_config, prices, serve};

const RULES: Rules = Rules { window: 30, toleranceBps: [5, 10, 10, 10, 10, 10, 10, 15] };
/// When the reference window of a quote at `TS` is complete: its 30 s past `TS`, then the publication margin.
const COMPLETE: i64 = TS + 30_000 + PUBLICATION_MARGIN_MS;
/// A time well past it.
const LATER: i64 = COMPLETE + 3_600_000;

fn named(seq: u64, market: u32, source: &str, mid: &str, contract: &str) -> Named {
    Named { seq, market, source: source.to_owned(), mid: mid.to_owned(), ts: TS as u64, contract: contract.to_owned() }
}

fn command(entry: LogEntry) -> engine_core::command::Sequenced {
    let LogEntry::Command(entry) = entry else { panic!("a command") };
    entry.sequenced
}

#[test]
fn only_the_named_quote_of_a_prices_command_is_held() {
    let quotes = [("coinbase", "100", TS, None), ("kraken", "100.5", TS, None), ("massive", "5000", TS, Some("ESZ6"))];
    let held_in = |named: &Named| held(&command(prices(3, BTC, &quotes)), named);
    assert_eq!(held_in(&named(3, BTC, "coinbase", "100", "")), Some(fixed("100")));
    assert_eq!(held_in(&named(3, BTC, "coinbase", "100.000", "")), None, "the mid spelt otherwise than the log");
    assert_eq!(held_in(&named(3, BTC, "coinbase", "100.0", "")), None, "the mid spelt otherwise than the log");
    assert_eq!(held_in(&named(3, BTC, "kraken", "100.5", "")), Some(fixed("100.5")), "the log's own spelling");
    assert_eq!(held_in(&named(3, BTC, "massive", "5000", "ESZ6")), Some(fixed("5000")), "with its contract");
    assert_eq!(held_in(&named(3, EUR, "coinbase", "100", "")), None, "another market");
    assert_eq!(held_in(&named(3, BTC, "bitstamp", "100", "")), None, "another source");
    assert_eq!(held_in(&named(3, BTC, "coinbase", "100.1", "")), None, "another mid");
    assert_eq!(held_in(&named(3, BTC, "coinbase", "1e2", "")), None, "a mid that does not parse");
    assert_eq!(held_in(&named(3, BTC, "massive", "5000", "")), None, "no contract for a contract's quote");
    assert_eq!(held_in(&named(3, BTC, "coinbase", "100", "ESZ6")), None, "a contract for a spot quote");
    assert_eq!(held_in(&Named { ts: TS as u64 + 1, ..named(3, BTC, "coinbase", "100", "") }), None, "another time");
    let listing = command(crate::vote::tests::listing(1, BTC, AssetClass::Crypto));
    assert_eq!(held(&listing, &named(1, BTC, "coinbase", "100", "")), None, "not a Prices command");
}

#[test]
fn a_source_maps_to_its_venues_product_for_the_market_and_contract() {
    let dir = crate::test_support::scratch_dir("vote-product");
    let venues = load_venues(&node_config(&dir)).unwrap();
    let product = |source, market, contract| product_of(&venues, source, market, contract);
    let expected = |venue, symbol: &str, feed| Some(Product { venue, symbol: symbol.to_owned(), feed });
    assert_eq!(product("coinbase", BTC, None), expected(Venue::Coinbase, "BTC-USD", Feed::Crypto));
    assert_eq!(product("kraken", BTC, None), expected(Venue::Kraken, "BTC/USD", Feed::Crypto));
    assert_eq!(product("massive", EUR, None), expected(Venue::Massive, "EUR-USD", Feed::Forex));
    assert_eq!(product("coinbase", EUR, None), None, "a market the source does not quote");
    assert_eq!(product("tradermade", EUR, None), None, "a source with no connection");
    assert_eq!(product("massive", EUR, Some("ESZ6")), None, "a contract the connection does not list");
}

/// Coinbase's stand-in, answering `trades` until `failing` is set.
async fn coinbase(trades: Vec<Value>, failing: Arc<Mutex<bool>>) -> String {
    let app = axum::Router::new()
        .route(
            "/api/v3/brokerage/market/products/{product}/ticker",
            get(move || {
                let (trades, failing) = (trades.clone(), *failing.lock().unwrap());
                async move {
                    match failing {
                        true => Err(axum::http::StatusCode::SERVICE_UNAVAILABLE),
                        false => Ok(Json(json!({"trades": trades}))),
                    }
                }
            }),
        )
        .route("/api/v3/brokerage/market/products/{product}/candles", get(|| async { Json(json!({"candles": []})) }));
    serve(app).await
}

fn trade(id: &str, price: &str) -> Value {
    let time = chrono::DateTime::from_timestamp_millis(TS).unwrap().to_rfc3339();
    json!({"trade_id": id, "price": price, "size": "1", "time": time})
}

#[tokio::test]
async fn each_rule_answers_as_every_honest_voter_does() {
    let quotes = [
        ("coinbase", "100", TS, None),
        ("coinbase", "99.8", TS + 1, None),
        ("bitstamp", "100", TS, None),
        ("kraken", "100.1", TS, None),
    ];
    let elsewhere = [("kraken", "1.1", TS, None), ("tradermade", "1.1", TS, None)];
    let entries =
        vec![prices(3, BTC, &quotes), prices(4, 5, &[("coinbase", "100", TS, None)]), prices(5, EUR, &elsewhere)];
    let dir = data_dir("vote-decide", entries);
    let mut catalog = Catalog::default();
    catalog.scan(&dir.join("copy"), u64::MAX).unwrap();
    let venues = load_venues(&node_config(&dir)).unwrap();
    let failing = Arc::new(Mutex::new(false));
    let url = coinbase(vec![trade("1", "99.95"), trade("2", "100.02")], failing.clone()).await;
    let sources =
        Sources::open(&SourcesSection { coinbase: Some(PublicSource { base_url: url }), ..SourcesSection::default() })
            .unwrap();
    let inputs = Inputs { catalog: &catalog, venues: &venues, sources: &sources };
    let copy = dir.join("copy");
    let at = |seq| held_at(&copy, seq).unwrap();
    let decided = |named: Named, near_end: bool| {
        let command = at(named.seq);
        let inputs = &inputs;
        async move { decide(inputs, 9, &named, (1, &RULES), &command, (LATER, near_end)).await }
    };
    let answer = |decision: anyhow::Result<Option<Decision>>| decision.unwrap().map(|decision| decision.answer);

    let inside = decided(named(3, BTC, "coinbase", "100", ""), false).await.unwrap().unwrap();
    assert_eq!(
        (inside.answer, inside.class, inside.tolerance_bps, inside.outside_bps),
        (Answer::Inside, Some(AssetClass::Crypto), Some(15), Some(0))
    );
    let reference = inside.reference.unwrap();
    assert_eq!(
        (reference.kind, reference.lo, reference.hi, reference.points),
        (Kind::Trades, fixed("99.95"), fixed("100.02"), 2)
    );
    // 99.8 lies 15.0075 bps below 99.95: past crypto's 15.
    let outside =
        decided(Named { ts: TS as u64 + 1, ..named(3, BTC, "coinbase", "99.8", "") }, false).await.unwrap().unwrap();
    assert_eq!((outside.answer, outside.outside_bps), (Answer::Outside, Some(15)));
    assert_eq!(answer(decided(named(3, BTC, "kraken", "100", ""), false).await), Some(Answer::Inside), "no such quote");
    assert_eq!(
        answer(decided(named(4, 5, "coinbase", "100", ""), false).await),
        Some(Answer::Inconclusive),
        "no class"
    );
    let unread = decided(named(3, BTC, "bitstamp", "100", ""), false).await.unwrap().unwrap();
    assert_eq!(
        (unread.answer, unread.abstained),
        (Answer::Inconclusive, false),
        "a venue no voter reads: {}",
        unread.reason
    );
    // Kraken is a venue voters read, but this voter's node config, as an older release's may, lists no Kraken product
    // of EUR-USD: it abstains, as others may read it. TraderMade is a venue no voter reads: inconclusive for all.
    let stale = decided(named(5, EUR, "kraken", "1.1", ""), false).await.unwrap().unwrap();
    assert!(stale.abstained && stale.reason == "the node config lacks the quote's product", "{}", stale.reason);
    let unread = decided(named(5, EUR, "tradermade", "1.1", ""), false).await.unwrap().unwrap();
    assert_eq!((unread.answer, unread.abstained), (Answer::Inconclusive, false), "{}", unread.reason);
    // Kraken is a venue voters read, but this one has no section for it: it abstains, as others may read it.
    let keyless = decided(named(3, BTC, "kraken", "100.1", ""), false).await.unwrap().unwrap();
    assert!(keyless.abstained && keyless.reason.contains("[vote.sources.kraken]"), "{}", keyless.reason);
    assert_eq!(answer(decided(named(9, BTC, "coinbase", "100", ""), false).await), None, "the copy lacks the command");
    assert_eq!(answer(decided(named(9, BTC, "coinbase", "100", ""), true).await), Some(Answer::Inconclusive));
    *failing.lock().unwrap() = true;
    assert!(decided(named(3, BTC, "coinbase", "100", ""), false).await.is_err(), "tried again at the next poll");
    let late = decided(named(3, BTC, "coinbase", "100", ""), true).await.unwrap().unwrap();
    assert!(late.abstained, "near the window's end, a venue that does not answer is an abstention: {}", late.reason);
    // A catalog that has not read through the command waits too, and near the window's end it is this voter's lag
    // alone: it abstains.
    let behind = Inputs { catalog: &Catalog::default(), venues: &venues, sources: &sources };
    let (command, quote) = (at(3), named(3, BTC, "coinbase", "100", ""));
    let waits = decide(&behind, 9, &quote, (1, &RULES), &command, (LATER, false));
    assert_eq!(answer(waits.await), None);
    let lags = decide(&behind, 9, &quote, (1, &RULES), &command, (LATER, true)).await.unwrap().unwrap();
    assert!(lags.abstained && lags.reason.contains("own scan"), "{}", lags.reason);
    // A copy the watcher has not checked is read for nothing, and near the window's end the voter abstains.
    let unchecked = decide(&inputs, 9, &quote, (1, &RULES), &Held::Unchecked, (LATER, false));
    assert_eq!(answer(unchecked.await), None);
    let unchecked = decide(&inputs, 9, &quote, (1, &RULES), &Held::Unchecked, (LATER, true)).await.unwrap().unwrap();
    assert!(unchecked.abstained && unchecked.reason.contains("not checked"), "{}", unchecked.reason);
}

#[tokio::test]
async fn no_history_is_read_before_the_reference_window_is_complete() {
    let dir = data_dir("vote-decide-complete", vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    let mut catalog = Catalog::default();
    catalog.scan(&dir.join("copy"), u64::MAX).unwrap();
    let venues = load_venues(&node_config(&dir)).unwrap();
    // The venue fails, so any read of it shows: a decision before the window is complete must not reach it.
    let url = coinbase(vec![trade("1", "100")], Arc::new(Mutex::new(true))).await;
    let sources =
        Sources::open(&SourcesSection { coinbase: Some(PublicSource { base_url: url }), ..SourcesSection::default() })
            .unwrap();
    let inputs = Inputs { catalog: &catalog, venues: &venues, sources: &sources };
    let (command, quote) = (held_at(&dir.join("copy"), 3).unwrap(), named(3, BTC, "coinbase", "100", ""));
    let at = |now: i64, near_end: bool| decide(&inputs, 9, &quote, (1, &RULES), &command, (now, near_end));
    // A second before the window is complete, by a block's whole seconds, the decision waits, reading nothing.
    assert!(at(COMPLETE - 1_000, false).await.unwrap().is_none(), "the decision waits for the window");
    let early = at(COMPLETE - 1_000, true).await.unwrap().unwrap();
    assert_eq!(early.answer, Answer::Inconclusive, "near the commit window's end: {}", early.reason);
    assert_eq!(early.reference, None, "nothing read");
    // From the moment it is complete, the venue is read: here it fails, which is an error to try again.
    assert!(at(COMPLETE, false).await.is_err(), "the venue is read once the window is complete");
}

#[tokio::test]
async fn a_venue_with_no_reference_data_is_inconclusive() {
    let dir = data_dir("vote-decide-empty", vec![prices(3, BTC, &[("coinbase", "100", TS, None)])]);
    let mut catalog = Catalog::default();
    catalog.scan(&dir.join("copy"), u64::MAX).unwrap();
    let venues = load_venues(&node_config(&dir)).unwrap();
    let url = coinbase(Vec::new(), Arc::new(Mutex::new(false))).await;
    let sources =
        Sources::open(&SourcesSection { coinbase: Some(PublicSource { base_url: url }), ..SourcesSection::default() })
            .unwrap();
    let inputs = Inputs { catalog: &catalog, venues: &venues, sources: &sources };
    let (command, quote) = (held_at(&dir.join("copy"), 3).unwrap(), named(3, BTC, "coinbase", "100", ""));
    let decision = decide(&inputs, 9, &quote, (1, &RULES), &command, (LATER, false));
    let decision = decision.await.unwrap().unwrap();
    assert_eq!((decision.answer, decision.reference), (Answer::Inconclusive, None), "{}", decision.reason);
}
