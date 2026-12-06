//! Option series from `V104`, through `Engine::apply`: listing one under the parameters' bounds, the
//! operator's surface for its expiry, a mark derived from the underlying's index, the surface and time,
//! and a replay that reaches the same root. A series is never open, so nothing trades it.

mod common;

use chrono::{DateTime, TimeZone, Utc};
use common::close_spread::trade;
use common::genesis::node_genesis;
use common::session_keys::funded_at;
use common::spreads::tenths;
use common::{BTC, ETH, Harness, f, market};
use engine_core::command::AdminCommand;
use engine_core::event::Event;
use engine_core::market::MarketSpec;
use engine_core::operator_bounds::{NOTICE_MS, ParamsNotice};
use engine_core::options::{MAX_HORIZON_MS, OptionConfig, OptionKind, OptionSpec, SurfaceChange, price, vol_at};
use engine_core::params::ProtocolParams;
use engine_core::protocol::ProtocolVersion;
use engine_core::session::Schedule;
use engine_core::types::{AssetClass, MarketId};
use engine_core::{Engine, Fixed};

const DAY_MS: i64 = 86_400_000;
/// The first series' market id, with the next ones counting up from it.
const FIRST: MarketId = 100;

fn bounds() -> OptionConfig {
    OptionConfig {
        min_vol: f("0.2"),
        max_vol: f("3"),
        max_skew: f("2"),
        max_curvature: f("10"),
        max_level_step: f("0.1"),
        surface_ttl_ms: 600_000,
        max_series: 3,
    }
}

/// The access-screened `V104` setup (client 1 holding 100000, BTC priced at 100000) with the option bounds named
/// as they are after launch: by a notice of seven days, then applied.
fn launched() -> Harness {
    launched_with(bounds())
}

fn launched_with(options: OptionConfig) -> Harness {
    let (mut h, _, _) = funded_at(ProtocolVersion::V104);
    let at = h.ts + NOTICE_MS;
    h.operator_admin(AdminCommand::AnnounceParams(ParamsNotice {
        options: Some(options),
        effective_at: at,
        ..ParamsNotice::default()
    }));
    h.advance_to(at);
    let params = ProtocolParams { options: Some(options), ..h.engine.params().unwrap().clone() };
    h.operator_admin(AdminCommand::SetParams(params));
    h
}

fn expiry(h: &Harness, days: i64) -> DateTime<Utc> {
    Utc.timestamp_millis_opt(h.ts + days * DAY_MS).unwrap()
}

fn series(id: MarketId, kind: OptionKind, strike: &str, expiry: DateTime<Utc>) -> MarketSpec {
    let spec = market(id, &format!("BTC-{id}"), AssetClass::Crypto, Schedule::AlwaysOpen, 1_000);
    MarketSpec {
        spread_tiers: tenths(&[(Some(1_000_000), 10), (Some(5_000_000), 20), (None, 50)]),
        option: Some(OptionSpec { underlying: BTC, kind, strike: f(strike), expiry }),
        ..spec
    }
}

fn list(h: &mut Harness, spec: MarketSpec) -> Vec<Event> {
    h.operate(AdminCommand::UpsertMarket(spec))
}

fn refused(events: &[Event], reason: &str) {
    assert!(
        events.iter().any(|e| matches!(e, Event::AdminRejected { reason: r } if r.contains(reason))),
        "wanted a refusal naming {reason:?}: {events:?}"
    );
}

fn surface(h: &mut Harness, underlying: MarketId, expiry: DateTime<Utc>, level: &str, skew: &str) -> Vec<Event> {
    let command = AdminCommand::SetOptionSurface(SurfaceChange {
        underlying,
        expiry,
        level: f(level),
        skew: f(skew),
        curvature: f("0"),
    });
    h.operate(command)
}

fn mark(h: &Harness, id: MarketId) -> Option<Fixed> {
    h.engine.markets()[&id].mark
}

#[test]
fn a_series_lists_with_no_mark_and_is_never_open() {
    let mut h = launched();
    let when = expiry(&h, 30);
    assert_eq!(list(&mut h, series(FIRST, OptionKind::Call, "100000", when)), [Event::AdminApplied]);
    let listed = &h.engine.markets()[&FIRST];
    assert_eq!(listed.mark, None);
    assert!(!listed.open, "an option series is not tradable yet");
    // Time and prices passing never open it.
    h.advance(DAY_MS);
    h.price(BTC, "101000");
    assert!(!h.engine.markets()[&FIRST].open);
}

#[test]
fn a_listing_that_breaks_the_rules_is_refused_and_lists_nothing() {
    let mut h = launched();
    let when = expiry(&h, 30);
    let call = |id, strike: &str| series(id, OptionKind::Call, strike, when);
    let option = |spec: &MarketSpec| spec.option.clone().unwrap();

    refused(&list(&mut h, call(FIRST, "0")), "strike");
    refused(&list(&mut h, call(FIRST, "100000").with_underlying(77)), "not another listed market");
    refused(&list(&mut h, call(FIRST, "100000").with_underlying(FIRST)), "not another listed market");
    let now = expiry(&h, 0);
    refused(&list(&mut h, series(FIRST, OptionKind::Call, "100000", now)), "in the future");
    let far = Utc.timestamp_millis_opt(h.ts + MAX_HORIZON_MS + 1).unwrap();
    refused(&list(&mut h, series(FIRST, OptionKind::Call, "100000", far)), "within two years");
    let weekend = MarketSpec { weekend_margin_bps: 100, schedule: common::us_equities(), ..call(FIRST, "100000") };
    refused(&list(&mut h, weekend), "no weekend margin");
    assert!(!h.engine.markets().contains_key(&FIRST));

    assert_eq!(list(&mut h, call(FIRST, "100000")), [Event::AdminApplied]);
    refused(&list(&mut h, call(FIRST + 1, "100000")), "already lists this option");
    // An option on an option, and a quote in another currency.
    let on_series =
        MarketSpec { option: Some(OptionSpec { underlying: FIRST, ..option(&call(0, "1")) }), ..call(FIRST + 1, "1") };
    refused(&list(&mut h, on_series), "neither an option series nor a knock-out market");
    // A series quoted in another currency, naming futures contracts, or on a share or an index.
    let euro = engine_core::market::QuoteCurrency::Eur { fx_market: ETH };
    refused(&list(&mut h, MarketSpec { quote_currency: euro, ..call(FIRST + 1, "110000") }), "quoted in USD");
    let contract = engine_core::futures::FuturesContract { contract: "BTCZ6".into(), from: when };
    refused(
        &list(&mut h, MarketSpec { contracts: vec![contract], ..call(FIRST + 1, "110000") }),
        "no futures contracts",
    );
    refused(&list(&mut h, call(FIRST + 1, "110000").with_underlying(common::AAPL)), "takes no dividend or split");
    // An expiry with a fraction of a millisecond, which a surface keyed in milliseconds would merge.
    let fraction = when + chrono::Duration::nanoseconds(1);
    refused(&list(&mut h, series(FIRST + 1, OptionKind::Call, "100000", fraction)), "whole millisecond");
    // The cap on series ever listed.
    assert_eq!(list(&mut h, call(FIRST + 1, "110000")), [Event::AdminApplied]);
    assert_eq!(list(&mut h, call(FIRST + 2, "120000")), [Event::AdminApplied]);
    refused(&list(&mut h, call(FIRST + 3, "130000")), "the most the bounds allow");
}

trait WithUnderlying {
    fn with_underlying(self, id: MarketId) -> Self;
}

impl WithUnderlying for MarketSpec {
    fn with_underlying(mut self, id: MarketId) -> Self {
        self.option.as_mut().unwrap().underlying = id;
        self
    }
}

#[test]
fn a_series_never_changes_what_it_is_and_an_ordinary_market_never_becomes_one() {
    let mut h = launched();
    let when = expiry(&h, 30);
    list(&mut h, series(FIRST, OptionKind::Call, "100000", when));
    refused(&list(&mut h, series(FIRST, OptionKind::Put, "100000", when)), "keeps an option series'");
    refused(&list(&mut h, series(FIRST, OptionKind::Call, "99000", when)), "keeps an option series'");
    let plain = market(FIRST, "BTC-100", AssetClass::Crypto, Schedule::AlwaysOpen, 1_000);
    refused(&list(&mut h, plain), "stays an option series");
    // A relisting that keeps the option part still holds it to USD, which its derived USD marks assume.
    let euro = engine_core::market::QuoteCurrency::Eur { fx_market: ETH };
    let relisted = MarketSpec { quote_currency: euro, ..h.engine.markets()[&FIRST].spec.clone() };
    refused(&list(&mut h, relisted), "quoted in USD");
    let eth = h.engine.markets()[&ETH].spec.clone();
    let option = Some(OptionSpec { underlying: BTC, kind: OptionKind::Call, strike: f("1"), expiry: when });
    refused(&list(&mut h, MarketSpec { option, ..eth }), "keeps an option series'");
}

#[test]
fn option_series_and_bounds_need_v104_and_a_launched_log_changes_its_bounds_only_by_notice() {
    let mut old = node_genesis(ProtocolVersion::V94, common::start());
    let params = old.engine.params().unwrap().clone();
    // The bounds may be named before the version, for its activation to take up, but no series lists.
    let events = old.operate(AdminCommand::SetParams(ProtocolParams { options: Some(bounds()), ..params }));
    assert_eq!(events, [Event::AdminApplied]);
    let when = expiry(&old, 30);
    refused(&list(&mut old, series(FIRST, OptionKind::Call, "100000", when)), "needs protocol V104");

    let mut h = launched();
    let current = h.engine.params().unwrap().clone();
    let same = h.operate(AdminCommand::SetParams(current.clone()));
    assert!(same.contains(&Event::AdminApplied), "{same:?}");
    let wider = OptionConfig { max_vol: f("4"), ..bounds() };
    let events = h.operate(AdminCommand::SetParams(ProtocolParams { options: Some(wider), ..current }));
    refused(&events, "needs a notice");
    let unbounded = OptionConfig { max_series: 0, ..bounds() };
    let mut fresh = node_genesis(ProtocolVersion::V104, common::start());
    let params = fresh.engine.params().unwrap().clone();
    let events = fresh.operate(AdminCommand::SetParams(ProtocolParams { options: Some(unbounded), ..params }));
    refused(&events, "max_series");
    // With no bounds in the parameters no series lists.
    let when = expiry(&fresh, 30);
    refused(&list(&mut fresh, series(FIRST, OptionKind::Call, "100000", when)), "name no option bounds");
}

#[test]
fn a_surface_is_set_only_for_a_listed_expiry_within_the_bounds() {
    let mut h = launched();
    let when = expiry(&h, 30);
    refused(&surface(&mut h, BTC, when, "0.6", "0"), "no option series");
    list(&mut h, series(FIRST, OptionKind::Call, "100000", when));
    refused(&surface(&mut h, BTC, when, "0.1", "0"), "outside the option bounds");
    refused(&surface(&mut h, BTC, when, "3.5", "0"), "outside the option bounds");
    refused(&surface(&mut h, BTC, when, "0.6", "2.5"), "outside the option bounds");
    refused(&surface(&mut h, BTC, when, "0.6", "-2.5"), "outside the option bounds");
    refused(&surface(&mut h, ETH, when, "0.6", "0"), "no option series");
    let curved = AdminCommand::SetOptionSurface(SurfaceChange {
        underlying: BTC,
        expiry: when,
        level: f("0.6"),
        skew: f("0"),
        curvature: f("-1"),
    });
    refused(&h.operate(curved), "outside the option bounds");
    assert_eq!(h.engine.option_surface(BTC, when.timestamp_millis()), None);

    assert_eq!(surface(&mut h, BTC, when, "0.6", "-0.3"), [Event::AdminApplied]);
    let held = h.engine.option_surface(BTC, when.timestamp_millis()).unwrap();
    assert_eq!((held.level, held.skew, held.set_at_ms), (f("0.6"), f("-0.3"), h.ts));
    // A surface moves by at most its range's share of the lifetime that has passed: with the same time a
    // run of replacements gains nothing.
    refused(&surface(&mut h, BTC, when, "0.65", "-0.3"), "faster");
    refused(&surface(&mut h, BTC, when, "0.6", "-0.2"), "faster");
    h.advance(bounds().surface_ttl_ms / 2);
    // Half a lifetime allows half the step, 0.05, and half the skew range, 2.
    refused(&surface(&mut h, BTC, when, "0.66", "-0.3"), "faster");
    assert_eq!(surface(&mut h, BTC, when, "0.65", "0.4"), [Event::AdminApplied]);
    let swung = AdminCommand::SetOptionSurface(SurfaceChange {
        underlying: BTC,
        expiry: when,
        level: f("0.65"),
        skew: f("0.4"),
        curvature: f("6"),
    });
    h.advance(bounds().surface_ttl_ms / 2);
    refused(&h.operate(swung), "faster");
    h.advance(bounds().surface_ttl_ms);
    // A whole lifetime or more allows the whole step.
    assert_eq!(surface(&mut h, BTC, when, "0.75", "0.4"), [Event::AdminApplied]);
}

#[test]
fn a_surface_after_expiry_or_signed_by_another_key_is_refused() {
    let mut h = launched();
    let when = expiry(&h, 1);
    list(&mut h, series(FIRST, OptionKind::Call, "100000", when));
    let command = AdminCommand::SetOptionSurface(SurfaceChange {
        underlying: BTC,
        expiry: when,
        level: f("0.6"),
        skew: f("0"),
        curvature: f("0"),
    });
    refused(&h.operate_as(9, command.clone()), "");
    assert_eq!(h.engine.option_surface(BTC, when.timestamp_millis()), None);
    h.advance(2 * DAY_MS);
    refused(&h.operate(command), "expiry has passed");
}

#[test]
fn a_mark_follows_the_index_the_surface_and_time() {
    let mut h = launched();
    let when = expiry(&h, 30);
    let (call, put) = (FIRST, FIRST + 1);
    list(&mut h, series(call, OptionKind::Call, "100000", when));
    list(&mut h, series(put, OptionKind::Put, "90000", when));
    assert_eq!((mark(&h, call), mark(&h, put)), (None, None));

    // A surface reprices from the underlying's current mark, at the sequenced time.
    surface(&mut h, BTC, when, "0.6", "0");
    let config = bounds();
    let held = *h.engine.option_surface(BTC, when.timestamp_millis()).unwrap();
    let expected = |h: &Harness, kind, strike: &str, spot: &str| {
        let (spot, strike) = (f(spot), f(strike));
        let vol = vol_at(&config, &held, spot, strike).unwrap();
        price(kind, spot, strike, vol, when.timestamp_millis() - h.ts).unwrap()
    };
    assert_eq!(mark(&h, call), Some(expected(&h, OptionKind::Call, "100000", "100000")));
    assert_eq!(mark(&h, put), Some(expected(&h, OptionKind::Put, "90000", "100000")));
    let at_the_money = mark(&h, call).unwrap();
    // An at-the-money call is worth about 0.4 * vol * sqrt(T) of the spot: 0.4 * 0.6 * sqrt(30 / 365) * 100000.
    assert!(at_the_money > f("6000") && at_the_money < f("9000"), "{at_the_money}");

    // A higher index lifts the call and lowers the put.
    h.advance(1_000);
    h.price(BTC, "105000");
    assert_eq!(mark(&h, call), Some(expected(&h, OptionKind::Call, "100000", "105000")));
    assert_eq!(mark(&h, put), Some(expected(&h, OptionKind::Put, "90000", "105000")));
    assert!(mark(&h, call).unwrap() > at_the_money);
    assert!(mark(&h, put).unwrap() < expected(&h, OptionKind::Put, "90000", "100000"));

    // A day on at the same index the call has lost time value.
    let before = mark(&h, call).unwrap();
    h.advance(DAY_MS);
    h.price(BTC, "105000");
    surface(&mut h, BTC, when, "0.6", "0");
    assert!(mark(&h, call).unwrap() < before, "theta: {} against {before}", mark(&h, call).unwrap());
    assert_eq!(mark(&h, call), Some(expected(&h, OptionKind::Call, "100000", "105000")));
}

#[test]
fn a_stale_surface_leaves_the_mark_and_a_series_past_expiry_is_intrinsic() {
    let mut h = launched();
    let when = expiry(&h, 1);
    list(&mut h, series(FIRST, OptionKind::Call, "95000", when));
    surface(&mut h, BTC, when, "0.6", "0");
    let live = mark(&h, FIRST).unwrap();
    // Past the surface's lifetime a new index leaves the mark where it was.
    h.advance(bounds().surface_ttl_ms + 1);
    h.price(BTC, "120000");
    assert_eq!(mark(&h, FIRST), Some(live));
    // At expiry the mark is the intrinsic value at the index, which needs no surface: this one went stale.
    h.advance_to(when.timestamp_millis() + 1_000);
    h.price(BTC, "120000");
    assert_eq!(mark(&h, FIRST), Some(f("25000")));
    h.price(BTC, "90000");
    assert_eq!(mark(&h, FIRST), Some(Fixed::ZERO));
    // A series that never had a surface is marked at expiry too.
    let mut bare = launched();
    let soon = expiry(&bare, 1);
    list(&mut bare, series(FIRST, OptionKind::Put, "100000", soon));
    bare.advance_to(soon.timestamp_millis());
    bare.price(BTC, "93000");
    assert_eq!(mark(&bare, FIRST), Some(f("7000")));
}

#[test]
fn a_replay_reaches_the_same_root_and_the_surface_is_in_it() {
    let mut h = launched();
    let when = expiry(&h, 30);
    list(&mut h, series(FIRST, OptionKind::Call, "100000", when));
    let without = h.engine.state_root();
    surface(&mut h, BTC, when, "0.6", "-0.3");
    assert_ne!(h.engine.state_root(), without, "the surface is in the root");
    for step in 0..5 {
        h.advance(60_000);
        h.price(BTC, &format!("{}", 100_000 + step * 500));
    }
    let expected = h.engine.state_root();
    let mut replica = Engine::new();
    for sequenced in &h.log {
        replica.apply(sequenced).unwrap();
    }
    assert_eq!(replica.state_root(), expected);
    assert_eq!(replica.markets()[&FIRST].mark, h.engine.markets()[&FIRST].mark);
    assert_eq!(
        replica.option_surface(BTC, when.timestamp_millis()),
        h.engine.option_surface(BTC, when.timestamp_millis())
    );
}

#[test]
fn a_series_takes_no_order() {
    let mut h = launched();
    let when = expiry(&h, 30);
    list(&mut h, series(FIRST, OptionKind::Call, "100000", when));
    surface(&mut h, BTC, when, "0.6", "0");
    let client = common::Client::new(1);
    let events = trade(&mut h, &client, FIRST, engine_core::types::Side::Buy, "1", "7000");
    let closed = |e: &Event| matches!(e, Event::OrderRejected { reason: engine_core::event::Reject::MarketClosed, .. });
    assert!(events.iter().any(closed), "{events:?}");
    assert!(!events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
    assert_eq!(h.engine.markets()[&FIRST].client_qty, Fixed::ZERO);
    // Nor does a resting order rest on it, of either kind.
    for kind in [
        engine_core::command::OrderKind::Limit { price: f("1000") },
        engine_core::command::OrderKind::Stop { price: f("9000") },
    ] {
        let events = common::close_spread::rest(&mut h, &client, FIRST, engine_core::types::Side::Buy, "1", kind);
        assert!(events.iter().any(closed), "{events:?}");
        assert!(!events.iter().any(|e| matches!(e, Event::OrderAccepted { .. })), "{events:?}");
    }
    assert!(h.engine.markets()[&FIRST].resting.is_empty());
}

#[test]
fn a_series_has_no_maximum_leverage_in_the_margin_standing() {
    let mut h = launched();
    let when = expiry(&h, 30);
    list(&mut h, series(FIRST, OptionKind::Call, "100000", when));
    let standing = h.engine.margin_standing(common::Client::new(1).account).expect("a credited account");
    assert!(!standing.max_leverage.contains_key(&FIRST), "{:?}", standing.max_leverage);
    assert!(standing.max_leverage.contains_key(&BTC), "an ordinary market keeps its leverage");
}

#[test]
fn a_series_takes_no_venue_quotes() {
    let mut h = launched();
    let when = expiry(&h, 30);
    list(&mut h, series(FIRST, OptionKind::Call, "100000", when));
    let events = h.price(FIRST, "7000");
    assert!(
        events.iter().any(|e| matches!(e, Event::PricesRejected { reason, .. } if reason.contains("no venue quotes"))),
        "{events:?}"
    );
    let listed = &h.engine.markets()[&FIRST];
    assert!(listed.quotes.is_empty() && listed.mark.is_none() && listed.processed_index.is_none());
}

#[test]
fn an_underlying_stays_a_usd_market_that_takes_no_dividend_or_split() {
    let mut h = launched();
    let when = expiry(&h, 30);
    let btc = h.engine.markets()[&BTC].spec.clone();
    // With no series on it, a relisting is the ordinary checks' alone; with one, its class and quote stay.
    list(&mut h, series(FIRST, OptionKind::Call, "100000", when));
    let equity = MarketSpec { asset_class: AssetClass::Equity, ..btc.clone() };
    refused(&list(&mut h, equity), "has option series");
    let euro = MarketSpec { quote_currency: engine_core::market::QuoteCurrency::Eur { fx_market: ETH }, ..btc };
    refused(&list(&mut h, euro), "has option series");
}

#[test]
fn a_surface_needs_the_version_and_the_bounds_and_a_strike_stays_in_range() {
    let mut old = node_genesis(ProtocolVersion::V94, common::start());
    let when = expiry(&old, 30);
    refused(&surface(&mut old, BTC, when, "0.6", "0"), "needs protocol V104");
    let mut bare = node_genesis(ProtocolVersion::V104, common::start());
    let when = expiry(&bare, 30);
    refused(&surface(&mut bare, BTC, when, "0.6", "0"), "name no option bounds");
    let mut h = launched();
    let when = expiry(&h, 30);
    refused(&list(&mut h, series(FIRST, OptionKind::Call, "2000000000", when)), "strike");
}

/// A launch chain through the engine: 140 live series and 1,000 expired ones, one price at a time. Run by
/// hand: `cargo test -p engine-core --test options -- --ignored --nocapture`.
#[test]
#[ignore = "a benchmark"]
fn a_price_reprices_a_launch_chain() {
    let mut h = launched_with(OptionConfig { max_series: 1_200, ..bounds() });
    let mut id = FIRST;
    let soon = expiry(&h, 1);
    for strike in 0..1_000 {
        list(&mut h, series(id, OptionKind::Call, &format!("{}", 50_000 + strike * 50), soon));
        id += 1;
    }
    let days = [7, 14, 21, 28, 35, 42, 49];
    for day in days {
        let when = expiry(&h, day);
        for strike in 0..10 {
            for kind in [OptionKind::Call, OptionKind::Put] {
                list(&mut h, series(id, kind, &format!("{}", 80_000 + strike * 4_000), when));
                id += 1;
            }
        }
    }
    h.advance(2 * DAY_MS);
    for day in days {
        let when = expiry(&h, day - 2);
        assert_eq!(surface(&mut h, BTC, when, "0.6", "0").last(), Some(&Event::AdminApplied));
    }
    let started = std::time::Instant::now();
    for step in 0..200 {
        h.advance(1_000);
        h.price(BTC, &format!("{}", 100_000 + step * 10));
    }
    println!("{id} series, 140 live: {:?} a price", started.elapsed() / 200);
}

#[path = "options/governance.rs"]
mod governance;
#[path = "options/series.rs"]
mod series;
