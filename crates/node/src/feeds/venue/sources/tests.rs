//! A connection's symbols held to the sources each listing in force names: judged before the engine first answers and
//! at each answer, a mismatched symbol's quotes never reach the sequencer, and each hold alerts and resolves under one
//! key.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use engine_core::command::AdminCommand;
use engine_core::governance::PendingChange;
use engine_core::listing_bounds::ListingNotice;
use engine_core::market::{ListedSource, MarketSpec};
use engine_core::protocol::ProtocolVersion;
use serde_json::json;
use tokio::sync::mpsc;
use tracing::subscriber::set_default;
use tracing_subscriber::Layer;
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::registry;

use crate::alerts::{self, AlertLine, Routes, Severity, is_alert_callsite};
use crate::clock::now_ms;
use crate::feeds::tests::fake::FakeEngine;
use crate::feeds::venue::confirm::Confirmation;
use crate::feeds::venue::quiet_tests::{SYMBOL, at, feed_with_rules};
use crate::feeds::venue::quotes::Pending;
use crate::feeds::venue::sources::{Named, Verdict, contradicts, judge};
use crate::feeds::venue::{Held, Listings, VenueFeed};
use crate::metrics::Metrics;
use crate::sequencer::Request;

/// The alert key of a hold on the Kraken connection's `BTC/USD` for market 1.
const MISMATCH_KEY: &str = "feed_source_mismatch{feed=wss://ws.kraken.com/v2,market=1,symbol=BTC/USD,venue=kraken}";

#[test]
fn a_symbol_agrees_only_with_the_symbol_its_listing_names_for_its_source() {
    let listed = [source("kraken", "BTC/USD", &[]), source("coinbase", "BTC-USD", &[])];
    let spot = (&listed[..], true);
    assert_eq!(judge(spot, &[], "kraken", None, "BTC/USD"), Verdict::Agrees);
    assert_eq!(judge(spot, &[], "kraken", None, "XBT/USD"), Verdict::Mismatch("BTC/USD".into()));
    assert_eq!(judge(spot, &[], "bitstamp", None, "btcusd"), Verdict::Unnamed);
    // A listing that names no sources takes a quote from any.
    assert_eq!(judge((&[], true), &[], "bitstamp", None, "btcusd"), Verdict::Agrees);
    // A waiting change naming the connection's source under its symbol holds it back with no alert, and one naming it
    // under another symbol where the listing does not name it is a mismatch with the change.
    let pending = [source("bitstamp", "btcusd", &[]), source("kraken", "XBT/USD", &[])];
    assert_eq!(judge(spot, &[&pending[..]], "bitstamp", None, "btcusd"), Verdict::Pending);
    assert_eq!(judge(spot, &[&pending[..]], "kraken", None, "XBT/USD"), Verdict::Pending);
    assert_eq!(judge(spot, &[&pending[..]], "bitstamp", None, "BTC/USD"), Verdict::Mismatch("btcusd".into()));
    // Any waiting change naming the symbol holds it back, though a later one keeps the current listing's.
    assert_eq!(judge(spot, &[&pending[..], &listed[..]], "kraken", None, "XBT/USD"), Verdict::Pending);
    // The current listing decides while it agrees, whatever the change names.
    assert_eq!(judge(spot, &[&pending[..]], "kraken", None, "BTC/USD"), Verdict::Agrees);
    // A futures contract goes by the symbol the listing maps it to for the source.
    let futures = [source("massive", "ES", &[("ESZ6", "ESZ6"), ("ESH7", "ESH7")])];
    assert_eq!(judge((&futures, true), &[], "massive", Some("ESH7"), "ESH7"), Verdict::Agrees);
    assert_eq!(judge((&futures, true), &[], "massive", Some("ESH7"), "ESZ6"), Verdict::Mismatch("ESH7".into()));
    assert_eq!(judge((&futures, true), &[], "massive", Some("ESM7"), "ESM7"), Verdict::Unnamed);
    // A contract the listing does not name waits for a change that maps it, and is held to that change's symbol.
    let june = [source("massive", "ES", &[("ESH7", "ESH7"), ("ESM7", "ESM7")])];
    assert_eq!(judge((&futures, false), &[], "massive", Some("ESM7"), "ESM7"), Verdict::ContractUnnamed);
    assert_eq!(judge((&futures, false), &[&june[..]], "massive", Some("ESM7"), "ESM7"), Verdict::Pending);
    assert_eq!(
        judge((&futures, false), &[&june[..]], "massive", Some("ESM7"), "NQM7"),
        Verdict::Mismatch("ESM7".into())
    );
    // At its stamp, a quote is dropped only for a symbol the listing names its source under for another.
    assert_eq!(contradicts(&listed, "kraken", None, "XBT/USD"), Some("BTC/USD"));
    assert_eq!(contradicts(&listed, "kraken", None, "BTC/USD"), None);
    assert_eq!(contradicts(&listed, "bitstamp", None, "btcusd"), None);
}

/// A symbol whose source the listing names under another product is withheld from before the engine first answers,
/// so none of its quotes reaches the sequencer, under Critical `feed_source_mismatch` naming the market, the source,
/// the listed product and the symbol, while it resolves only `feed_source_unnamed`, which does not hold it. The
/// engine's answer keeps it withheld while the listing still disagrees, and an answer finding the two agree resolves it
/// and lets the next quote through.
#[tokio::test]
async fn a_mismatched_symbols_quotes_never_reach_the_sequencer_until_its_listing_agrees() {
    crate::test_support::keep_callsites_interested();
    let (layer, mut router) = alerts::channel(Routes::default(), Arc::new(Metrics::new()));
    let _logging = set_default(registry().with(layer.with_filter(filter_fn(is_alert_callsite))));
    let (feed, mut rx) = feed_with_rules(true);
    let mut feed = held_to(feed, Named { listed: vec![source("kraken", "XBT/USD", &[])], ..Named::default() });
    let started = router.take();
    let unnamed = MISMATCH_KEY.replace("feed_source_mismatch", "feed_source_unnamed");
    let keyed: Vec<_> = started.iter().map(|line| (line.key(), line.severity)).collect();
    assert_eq!(keyed, [(MISMATCH_KEY.to_owned(), Some(Severity::Critical)), (unnamed, None)]);
    let summary = &started[0].summary;
    assert!(["market 1", "kraken", "XBT/USD", "BTC/USD"].iter().all(|part| summary.contains(part)), "{summary}");
    let mut buffered = BTreeMap::from([(SYMBOL.to_owned(), Pending::default())]);
    let wall = now_ms();
    buffered.get_mut(SYMBOL).unwrap().add(at(100, wall), wall).unwrap();
    feed.emit(&mut buffered, &mut BTreeMap::new()).await.unwrap();
    assert!(rx.try_recv().is_err(), "a mismatched symbol's quote reached the sequencer");

    let engine = FakeEngine::new().naming(1, &[source("kraken", "XBT/USD", &[]), source("coinbase", "BTC-USD", &[])]);
    feed.confirmed(answer(&feed, &mut rx, &engine).await);
    buffered.get_mut(SYMBOL).unwrap().add(at(101, wall + 1), wall + 1).unwrap();
    feed.emit(&mut buffered, &mut BTreeMap::new()).await.unwrap();
    assert!(rx.try_recv().is_err(), "a quote went while the engine's listing still names another product");

    let engine = FakeEngine::new().naming(1, &[source("kraken", "BTC/USD", &[]), source("coinbase", "BTC-USD", &[])]);
    feed.confirmed(answer(&feed, &mut rx, &engine).await);
    buffered.get_mut(SYMBOL).unwrap().add(at(102, wall + 2), wall + 2).unwrap();
    feed.emit(&mut buffered, &mut BTreeMap::new()).await.unwrap();
    assert!(matches!(rx.try_recv(), Ok(Request::Quote { .. })), "the agreeing symbol's quote did not go");

    let keyed: Vec<_> = router.queued().iter().map(|line| (line.key(), line.severity)).collect();
    assert_eq!(keyed, [(MISMATCH_KEY.to_owned(), None)]);
}

/// A symbol whose source the engine's listing does not name is held back under Warning `feed_source_unnamed`, and one
/// that only a pending listing notice names under its symbol is held back with no alert, each until the listing names
/// it.
#[tokio::test]
async fn an_unnamed_source_warns_and_a_noticed_one_waits_without_an_alert() {
    crate::test_support::keep_callsites_interested();
    let (layer, mut router) = alerts::channel(Routes::default(), Arc::new(Metrics::new()));
    let _logging = set_default(registry().with(layer.with_filter(filter_fn(is_alert_callsite))));
    let (feed, mut rx) = feed_with_rules(true);
    let coinbase = source("coinbase", "BTC-USD", &[]);
    let pending = vec![vec![coinbase.clone(), source("kraken", "BTC/USD", &[])]];
    let mut feed = held_to(feed, Named { listed: vec![coinbase.clone()], pending, ..Named::default() });
    assert!(feed.is_held(SYMBOL) && paged(&router.take()).is_empty(), "a noticed source alerted or went");

    let engine = FakeEngine::new().naming(1, std::slice::from_ref(&coinbase));
    feed.confirmed(answer(&feed, &mut rx, &engine).await);
    assert!(feed.is_held(SYMBOL));
    feed.confirmed(Confirmation::default());
    assert!(!feed.is_held(SYMBOL));

    let key = "feed_source_unnamed{feed=wss://ws.kraken.com/v2,market=1,symbol=BTC/USD,venue=kraken}".to_owned();
    assert_eq!(paged(&router.queued()), [(key.clone(), Some(Severity::Warning)), (key, None)]);
}

/// A change waiting for the market counts as naming its sources: a connection quoting the symbol a listing notice or a
/// passed vote's waiting listing names is held back with no alert, until the notice lapses, when the listing alone
/// judges it and finds it mismatched.
#[tokio::test]
async fn a_waiting_notice_or_vote_holds_its_symbol_back_without_an_alert_until_the_notice_lapses() {
    crate::test_support::keep_callsites_interested();
    let (layer, mut router) = alerts::channel(Routes::default(), Arc::new(Metrics::new()));
    let _logging = set_default(registry().with(layer.with_filter(filter_fn(is_alert_callsite))));
    let (feed, mut rx) = feed_with_rules(true);
    let mut feed = held_to(feed, Named::default());
    let listed = [source("kraken", "XBT/USD", &[]), source("coinbase", "BTC-USD", &[])];
    let renamed = vec![source("kraken", "BTC/USD", &[]), source("coinbase", "BTC-USD", &[])];
    let now = FakeEngine::new().now();
    let notice = ListingNotice { markup_bps: None, sources: Some(renamed.clone()), ..ListingNotice::markup(0, now) };
    let notice = serde_json::to_value(notice).unwrap();
    let noticed = FakeEngine::new().naming(1, &listed).patched(|state| {
        state["operator_bounds"]["markups"]["1"] = notice;
    });
    feed.confirmed(answer(&feed, &mut rx, &noticed).await);
    assert!(feed.is_held(SYMBOL) && paged(&router.take()).is_empty(), "a noticed symbol alerted or went");

    let spec = MarketSpec { sources: renamed, ..FakeEngine::new().market(1) };
    let change = PendingChange { proposal: 1, command: AdminCommand::UpsertMarket(spec), basis: None, applies_at: now };
    let change = serde_json::to_value(change).unwrap();
    let voted =
        FakeEngine::new().naming(1, &listed).patched(|state| state["governance"]["pending"] = json!([change.clone()]));
    feed.confirmed(answer(&feed, &mut rx, &voted).await);
    assert!(feed.is_held(SYMBOL) && paged(&router.take()).is_empty(), "a voted symbol alerted or went");

    // Of two votes waiting, the earlier naming the symbol holds it back with no alert, whatever the later names.
    let later = MarketSpec { sources: vec![source("kraken", "BTC/USDT", &[])], ..FakeEngine::new().market(1) };
    let relist = AdminCommand::RelistMarkets { specs: vec![later] };
    let relisted = PendingChange { proposal: 2, command: relist, basis: None, applies_at: now + 1 };
    let changes = json!([change.clone(), serde_json::to_value(relisted).unwrap()]);
    let voted = FakeEngine::new().naming(1, &listed).patched(|state| state["governance"]["pending"] = changes);
    feed.confirmed(answer(&feed, &mut rx, &voted).await);
    assert!(feed.is_held(SYMBOL) && paged(&router.take()).is_empty(), "the earlier vote's symbol alerted or went");

    // From `V88` a notice lapses seven days after its time, and then names nothing.
    let lapsed = noticed.patched(|state| {
        state["protocol_version"] = json!(ProtocolVersion::V122);
        state["now"] = json!(now + 8 * 86_400_000);
    });
    feed.confirmed(answer(&feed, &mut rx, &lapsed).await);
    assert_eq!(paged(&router.queued()), [(MISMATCH_KEY.to_owned(), Some(Severity::Critical))]);
}

/// A warm feed held back before its node runs takes the sources its node's engine names as it goes live, and judges its
/// symbols by them before it sends what it kept, so a mismatched symbol's kept quote never reaches the sequencer.
#[tokio::test]
async fn a_warm_feed_judges_its_symbols_by_the_starts_listings_as_it_goes_live() {
    crate::test_support::keep_callsites_interested();
    let (layer, mut router) = alerts::channel(Routes::default(), Arc::new(Metrics::new()));
    let _logging = set_default(registry().with(layer.with_filter(filter_fn(is_alert_callsite))));
    let (feed, mut rx) = feed_with_rules(true);
    let (live, held_live) = tokio::sync::watch::channel(false);
    let (listings, held_listings) = tokio::sync::watch::channel(Arc::new(Listings::default()));
    let mut feed =
        feed.held_back_by(Held { live: held_live, hours: Arc::default(), listings: held_listings, send_idle: false });
    // Opened with no listings, as by a member with no copy, it judges nothing and reasserts nothing.
    assert!(router.take().is_empty(), "a feed with no listings logged a source alert or its health");
    let mut buffered = BTreeMap::from([(SYMBOL.to_owned(), Pending::default())]);
    let wall = now_ms();
    buffered.get_mut(SYMBOL).unwrap().add(at(100, wall), wall).unwrap();
    feed.emit(&mut buffered, &mut BTreeMap::new()).await.unwrap();
    assert!(rx.try_recv().is_err(), "a held-back feed sent something");

    let named = Named { listed: vec![source("kraken", "XBT/USD", &[])], ..Named::default() };
    listings.send_replace(Arc::new(BTreeMap::from([(1, named)])));
    live.send_replace(true);
    feed.emit(&mut buffered, &mut BTreeMap::new()).await.unwrap();
    assert!(matches!(rx.try_recv(), Ok(Request::Query(_))), "the first look once live asks the engine first");
    assert!(rx.try_recv().is_err(), "the kept quote of a mismatched symbol reached the sequencer");
    let keyed: Vec<_> = router.take().iter().map(|line| (line.key(), line.severity)).collect();
    let unnamed = MISMATCH_KEY.replace("feed_source_mismatch", "feed_source_unnamed");
    assert_eq!(keyed, [(MISMATCH_KEY.to_owned(), Some(Severity::Critical)), (unnamed, None)]);
}

// ── Helpers ──

/// The lines that page, by key and severity: each alert, and each resolve of a key that paged before it. A feed
/// reasserts its healthy symbols' health as it starts, which pages nothing where no episode is open.
fn paged(lines: &[AlertLine]) -> Vec<(String, Option<Severity>)> {
    let mut open = BTreeSet::new();
    let pages = lines.iter().filter(|line| match line.severity {
        Some(_) => {
            open.insert(line.key());
            true
        }
        None => open.remove(&line.key()),
    });
    pages.map(|line| (line.key(), line.severity)).collect()
}

fn source(name: &str, product: &str, contracts: &[(&str, &str)]) -> ListedSource {
    let contracts = contracts.iter().map(|(contract, symbol)| ((*contract).to_owned(), (*symbol).to_owned())).collect();
    ListedSource { name: name.into(), product: product.into(), contracts }
}

/// `feed`, started with market 1's sources named as `named` says.
fn held_to(feed: VenueFeed, named: Named) -> VenueFeed {
    let listings = tokio::sync::watch::channel(Arc::new(BTreeMap::from([(1, named)]))).1;
    feed.held_back_by(Held { listings, ..Held::never() })
}

/// The answer `engine` gives the feed's confirmation.
async fn answer(feed: &VenueFeed, rx: &mut mpsc::Receiver<Request>, engine: &FakeEngine) -> Confirmation {
    let reply = feed.confirm().await.unwrap();
    match rx.recv().await {
        Some(Request::Query(query)) => engine.answer(query),
        _ => panic!("the confirmation sent no question"),
    }
    reply.await.unwrap()
}
