//! The RWA price feeds' dev scenario offline: loopback stand-ins for Massive and TraderMade, the
//! vendors reached over TLS that price these markets, each reached over TLS a test CA certifies,
//! price an FX pair from both, and an index and a commodity from front futures contracts and a US
//! share from Massive alone, through the sequencer.
//! Before any position opens, a signed relisting adds the index's next contract, rolling in a few
//! seconds, after its last: added to a market that holds positions, a contract would need a notice of
//! seven days. The share's market is closed while the vendors start quoting it; once positions are
//! open, another relisting opens it two seconds on, and the index rolls across the positions it
//! holds. The log then replays with `engine replay`'s checks.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use chrono::{DateTime, Utc};
use engine_core::Fixed;
use engine_core::close_spread::CloseSpreadCeiling;
use engine_core::command::{Command, OrderKind};
use engine_core::event::Event;
use engine_core::futures::FuturesContract;
use engine_core::market::{MarketSpec, PriceRules};
use engine_core::types::{MarketId, Millis};
use tokio::task::{AbortHandle, JoinHandle};

use crate::clock::now_ms;
use crate::config::{ApiKey, Genesis, Venue, VenueConnection, VenueSymbol};
use crate::feeds::tests::fake::{WAIT, fast, listen};
use crate::feeds::tests::rwa_support::{Applied, TlsFront, around_the_clock, events_of, listing, priced, wait_for};
use crate::feeds::tests::scenario::Node;
use crate::feeds::tests::vendors::{KEY, Prices, serve_massive, serve_tradermade};
use crate::feeds::venue::{self, Credentials};
use crate::replay_path;
use crate::test_support::dev_config;

/// The dev genesis markets the scenario prices: EUR-USD, US 500, gold, and Apple.
const EURUSD: MarketId = 10;
const US500: MarketId = 20;
const GOLD: MarketId = 30;
const AAPL: MarketId = 40;
/// Far enough ahead that setup ends well before it, however long setup takes.
const LATER_MS: Millis = 600_000;
/// How long after its relisting US 500 rolls onto its next contract: past the first fills in it.
const ROLL_AFTER_MS: Millis = 4_000;

#[tokio::test]
#[ignore = "dev scenario, run by scripts/dev-rwa-feeds.sh"]
async fn dev_scenario_rwa_price_feeds() {
    let start = now_ms();
    let open_at = Arc::new(AtomicI64::new(start + LATER_MS));
    let apple =
        |open: Millis| MarketSpec { schedule: around_the_clock(Some((start - 60_000, open))), ..one_vendor(AAPL) };
    let us500 = |roll_at: Option<Millis>| {
        let next = roll_at.map(|roll_at| contract("ESH7", roll_at));
        let contracts = [Some(contract("ESZ6", start - 86_400_000)), next].into_iter().flatten().collect();
        MarketSpec { schedule: around_the_clock(None), contracts, ..one_vendor(US500) }
    };
    let gold = MarketSpec {
        schedule: around_the_clock(None),
        contracts: vec![contract("GCZ6", start - 86_400_000)],
        ..one_vendor(GOLD)
    };
    let eurusd = MarketSpec { schedule: around_the_clock(None), ..listing(EURUSD) };
    let genesis = genesis(vec![eurusd, us500(None), gold, apple(start + LATER_MS)]);
    let mut node = Node::boot("rwa", &genesis).await;
    let applied = node.record();
    let vendors = start_vendors(&node, &open_at).await;

    // EUR-USD prices from both vendors, at the median of their mids; the others from Massive's.
    node.wait_for_quotes(&[(EURUSD, "massive"), (EURUSD, "tradermade"), (US500, "massive"), (GOLD, "massive")]).await;
    node.deposit().await;
    // US 500 takes March, its next contract, while no account holds it, so the relisting needs no
    // notice; it rolls once the positions below are open.
    let roll_at = now_ms() + ROLL_AFTER_MS;
    node.relist(us500(Some(roll_at))).await;
    for (market, mid) in [(EURUSD, "1.08002"), (US500, "6000.5"), (GOLD, "2650.2")] {
        assert_eq!(fill_index(&node.buy(market, mid).await), Some(mid.parse().unwrap()), "market {market}");
    }

    // A buy limit above every Apple quote rests while its market is closed. The vendors quote it
    // throughout, at 200 before its open and 230 after, and only a quote after the open fills it.
    let limit = OrderKind::Limit { price: "240".parse().unwrap() };
    let events = node.buy_kind(AAPL, limit).await;
    assert!(matches!(events[..], [Event::OrderAccepted { .. }]), "{events:?}");
    let opens = now_ms() + 2_000;
    open_at.store(opens, Ordering::SeqCst);
    node.relist(apple(opens)).await;
    let fills = wait_for(WAIT, || Some(filled(&applied, AAPL)).filter(|fills| !fills.is_empty())).await;
    assert_eq!(fills.iter().map(|(_, index)| *index).collect::<Vec<_>>(), ["230.01".parse().unwrap()], "{fills:?}");
    assert!(fills[0].0 >= opens, "filled at {} before the open at {opens}", fills[0].0);
    assert!(priced(&applied, AAPL).iter().all(|(ts, _)| *ts >= opens), "Apple priced before its open");

    // US 500 rolls onto March at its roll time, 40 above December, across the position opened before
    // it, without its index moving.
    let rolled = Event::MarketRolled { market: US500, contract: "ESH7".into(), adjustment: "-40".parse().unwrap() };
    wait_for(WAIT * 2, || events_of(&applied).contains(&rolled).then_some(())).await;
    let opened = filled(&applied, US500);
    assert!(opened.first().is_some_and(|(ts, _)| *ts < roll_at), "US 500 opened at {opened:?}, not before {roll_at}");
    assert_eq!(fill_index(&node.buy(US500, "6000.5").await), Some("6000.5".parse().unwrap()));

    // No quote reached the engine for it to refuse: none from outside its market's hours, and
    // none for a contract it does not take.
    let refused: Vec<Event> =
        events_of(&applied).into_iter().filter(|event| matches!(event, Event::PricesRejected { .. })).collect();
    assert!(refused.is_empty(), "{refused:?}");

    // With the feeds stopped, the log replays: every root, signature, and event checks.
    vendors.into_iter().for_each(|task| task.abort());
    node.submit(Command::Tick).await;
    let replayed = replay_path(&node.dir).expect("the log replays");
    assert!(replayed.commands > 0 && replayed.checkpoints > 0);
}

// ── Helpers ──

/// The dev genesis's crypto markets and `markets`.
fn genesis(markets: Vec<MarketSpec>) -> Genesis {
    let mut genesis = dev_config().genesis;
    genesis.markets.retain(|market| [1, 2].contains(&market.id));
    genesis.close_spread_ceilings.retain(|ceiling| [1, 2].contains(&ceiling.market));
    // Every listed market takes a ceiling, or the genesis registry refuses to install.
    genesis
        .close_spread_ceilings
        .extend(markets.iter().map(|market| CloseSpreadCeiling { market: market.id, max_close_spread_bps: 30 }));
    genesis.markets.extend(markets);
    genesis
}

/// The listing of dev genesis market `id`, priced from one source: among the vendors reached over
/// TLS, only Massive quotes futures and US shares.
fn one_vendor(id: MarketId) -> MarketSpec {
    let spec = listing(id);
    MarketSpec { price_rules: PriceRules { min_sources: 1, ..spec.price_rules }, ..spec }
}

/// A contract rolling in at `from`.
fn contract(name: &str, from: Millis) -> FuturesContract {
    FuturesContract { contract: name.into(), from: DateTime::<Utc>::from_timestamp_millis(from).expect("in range") }
}

/// Each vendor's books: TraderMade's 0.00002 above Massive's, Apple 30 higher from `open_at`. Two
/// vendors' medians are the mean of their mids.
fn prices(venue: Venue, open_at: Arc<AtomicI64>) -> Prices {
    Arc::new(move |symbol, ts| {
        let (bid, ask) = match symbol {
            "EUR-USD" | "EURUSD" => ("1.08000", "1.08002"),
            "ESZ6" => ("6000", "6001"),
            "ESH7" => ("6040", "6041"),
            "GCZ6" => ("2650", "2650.4"),
            "AAPL" if ts < open_at.load(Ordering::SeqCst) => ("200", "200.02"),
            "AAPL" => ("230", "230.02"),
            _ => return None,
        };
        let shift = if venue == Venue::Tradermade { "0.00002" } else { "0" };
        let at = |price: &str| price.parse::<Fixed>().expect("a price") + shift.parse::<Fixed>().expect("a shift");
        Some((at(bid), at(ask)))
    })
}

/// Starts the loopback vendors, a TLS front for each, and the four feeds that read them over TLS:
/// Massive's FX, futures, and stocks feeds, and TraderMade. Aborting the returned tasks stops them
/// all.
async fn start_vendors(node: &Node, open_at: &Arc<AtomicI64>) -> Vec<AbortHandle> {
    let (massive, massive_plain) = listen().await;
    let (tradermade, tradermade_plain) = listen().await;
    let tls = TlsFront::new();
    let (massive_url, massive_front) = tls.relay(&massive_plain).await;
    let (tradermade_url, tradermade_front) = tls.relay(&tradermade_plain).await;
    let futures = [(US500, "ESZ6", Some("ESZ6")), (US500, "ESH7", Some("ESH7")), (GOLD, "GCZ6", Some("GCZ6"))];
    let feeds = [
        (Venue::Massive, format!("{massive_url}/forex"), vec![(EURUSD, "EUR-USD", None)]),
        (Venue::Massive, format!("{massive_url}/futures"), futures.to_vec()),
        (Venue::Massive, format!("{massive_url}/stocks"), vec![(AAPL, "AAPL", None)]),
        (Venue::Tradermade, tradermade_url, vec![(EURUSD, "EURUSD", None)]),
    ];
    let mut tasks: Vec<AbortHandle> = [
        serve_massive(massive, prices(Venue::Massive, open_at.clone())),
        serve_tradermade(tradermade, prices(Venue::Tradermade, open_at.clone())),
    ]
    .iter()
    .map(JoinHandle::abort_handle)
    .chain([massive_front, tradermade_front])
    .collect();
    for (venue, url, symbols) in feeds {
        let symbols = symbols
            .into_iter()
            .map(|(market, symbol, contract)| VenueSymbol {
                market,
                symbol: symbol.into(),
                contract: contract.map(Into::into),
            })
            .collect();
        let key = ApiKey::from_env("VENDOR_API_KEY", |_| Some(KEY.into())).expect("a key");
        let api_key_env = Some("VENDOR_API_KEY".into());
        let conn = VenueConnection {
            venue,
            url,
            api_key_env,
            api_key_secret: None,
            oauth: None,
            key_pair: None,
            warm: None,
            stamp_margin: None,
            symbols,
        };
        let credentials = Credentials::ApiKey(key);
        let feed = tokio::spawn(venue::run(conn, credentials, fast(WAIT), tls.client.clone(), node.tx.clone()));
        tasks.push(feed.abort_handle());
    }
    tasks
}

/// The stamp and index of each fill in `market`.
fn filled(applied: &Applied, market: MarketId) -> Vec<(Millis, Fixed)> {
    let applied = applied.lock().expect("recorder");
    applied
        .iter()
        .flat_map(|(ts, _, events)| events.iter().map(move |event| (*ts, event)))
        .filter_map(|(ts, event)| match event {
            Event::Fill(fill) if fill.market == market => Some((ts, fill.index)),
            _ => None,
        })
        .collect()
}

/// The index of the fill among `events`, if any.
fn fill_index(events: &[Event]) -> Option<Fixed> {
    events.iter().find_map(|event| if let Event::Fill(fill) = event { Some(fill.index) } else { None })
}
