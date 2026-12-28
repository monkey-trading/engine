//! The worst fixed part's state: the most markets the engine lists, each at every size cap and quoted by the most
//! sources a market holds, a pending listing notice on each, and as many binary strikes as the engine lists.
//!
//! Left out, since only a mirrored custody or staking contract, or days of sequenced time, can fill them: the waiting
//! elections, rotation sets, turns, haircuts and time in office of `V114`'s leaves, the pending votes, and benchmark
//! histories beyond one rate a name.

use chrono::{Datelike, TimeZone, Weekday};
use chrono_tz::America::New_York;
use engine_core::access::AccessPolicy;
use engine_core::auth::ClientAuth;
use engine_core::binary::{BinaryParams, BinaryUnderlying, ExpiryKind, MIN_SET_INTERVAL_MS, VolChange};
use engine_core::bounds::{MAX_FUTURES_CONTRACTS, MAX_MARGIN_BANDS, MAX_QUOTE_SOURCES, MAX_SPREAD_BANDS};
use engine_core::close_spread::CloseSpreadCeiling;
use engine_core::command::{AdminCommand, Command};
use engine_core::event::Event;
use engine_core::listing_bounds::ListingNotice;
use engine_core::market::{MAX_LISTED_MARKETS, MarketSpec};
use engine_core::operator_bounds::{NOTICE_MS, ParamsNotice};
use engine_core::params::ProtocolParams;
use engine_core::price::SourceQuote;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{MarketId, Millis};

use crate::common::at_caps::{calendar_at_caps, contracts, margin_bands, spread_bands};
use crate::common::close_spread::{ceilings, source_key};
use crate::common::session_keys::HOUR_MS;
use crate::common::{AAPL, BTC, CHAIN_ID, ETH, Harness, VAULT, f};
use crate::write::scaled;

/// The first id the markets list at.
const FILL: MarketId = 1_000;
/// The level the volatility is set at, in bps of one.
const LEVEL: i64 = 4_500;
/// How far each ladder reaches either side of the index, in bps of a deviation of the bet's life. These are the longest
/// reaches that still list at an index of `MID` and the volatility `LEVEL`, since a ladder of more than 64 strikes lists
/// none: each gives 63 strikes, where launch's 25,000 gives 13. Sixteen underlyings' two ladders then list past the
/// engine's 2,000, which it stops at.
const DAILY_HALF_BPS: i64 = 145_000;
const WEEKLY_HALF_BPS: i64 = 136_000;
/// The index every market is quoted at.
pub const MID: &str = "100";

/// The state and what is listed in it.
pub struct State {
    pub h: Harness,
    /// The most resting orders an account at the top volume tier may have.
    pub max_orders: usize,
    /// Those of them that are open at the clock, which an order can fill in.
    pub open: Vec<MarketId>,
    /// The binary strikes the engine listed.
    pub strikes: Vec<MarketId>,
}

/// The state, at a time every market is open (`Mon 00:15` in New York, inside each calendar's first window) with every
/// market quoted by the most sources and the pending notices in place.
pub fn build() -> State {
    let listed = scaled(MAX_LISTED_MARKETS);
    let underlyings = scaled(engine_core::binary::MAX_UNDERLYINGS).max(2);
    let mut h = Harness::v8(ClientAuth::Eip712 { chain_id: CHAIN_ID, vault: VAULT });
    let ceiling = ceilings().iter().find(|c| c.market == BTC).expect("BTC's ceiling").max_close_spread_bps;
    let mut registry = ceilings();
    registry.extend(
        (0..listed as MarketId).map(|n| CloseSpreadCeiling { market: FILL + n, max_close_spread_bps: ceiling }),
    );
    h.cmd(Command::Admin(AdminCommand::SetCloseSpreadCeilings { ceilings: registry }));
    h.admin(AdminCommand::SetAccessPolicy(AccessPolicy { source: source_key(), max_age_ms: 10 * HOUR_MS }));
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST });
    // The orders an account may rest at the top volume tier, which its owner's volume reaches (`families`).
    let tiers = h.engine.params().expect("parameters").volume_tiers.clone();
    let max_orders = tiers.last().expect("the launch volume tiers").max_resting_orders;
    let benchmark = format!("{:B<width$}", "SOFR", width = engine_core::bounds::MAX_BENCHMARK_NAME_BYTES);
    h.operator_admin(AdminCommand::SetBenchmarkRate { benchmark: benchmark.clone(), annual_bps: 430 });

    // BTC, ETH and AAPL are listed; the rest, the binary underlyings first, are crypto markets, then equities on a
    // calendar at every cap with a futures contract at every cap.
    let ids: Vec<MarketId> = (0..listed.saturating_sub(3) as MarketId).map(|n| FILL + n).collect();
    let crypto = h.engine.markets()[&BTC].spec.clone();
    let equity = h.engine.markets()[&AAPL].spec.clone();
    for (n, id) in ids.iter().enumerate() {
        let underlying = n + 2 < underlyings;
        let template = if underlying { &crypto } else { &equity };
        let mut spec = at_caps(template, *id, &benchmark, ceiling);
        if !underlying {
            spec.schedule = calendar_at_caps();
            spec.contracts = contracts(MAX_FUTURES_CONTRACTS);
        }
        h.operator_admin(AdminCommand::UpsertMarket(spec));
    }
    let markets: Vec<MarketId> = h.engine.markets().keys().copied().collect();
    assert_eq!(markets.len(), listed.max(3), "the markets listed");

    // The binary underlyings take their terms from BTC's, named after a notice of seven days and a vote's wait.
    let named: Vec<MarketId> = [BTC, ETH].into_iter().chain(ids.iter().copied().take(underlyings - 2)).collect();
    let at = h.ts + NOTICE_MS;
    let binaries =
        BinaryParams { underlyings: named.iter().map(|id| terms(*id)).collect(), ..crate::common::binaries::params() };
    h.operator_admin(AdminCommand::AnnounceParams(ParamsNotice {
        binaries: Some(Box::new(binaries.clone())),
        effective_at: at,
        ..ParamsNotice::default()
    }));
    h.advance_to(open_after(at));
    let current = h.engine.params().expect("parameters").clone();
    h.operator_admin(AdminCommand::SetParams(ProtocolParams { binaries: Some(binaries), ..current }));

    // Every underlying's volatility level lists its ladders, each set a step after the one before.
    let closed = quote_all(&mut h, &markets);
    println!("GUEST state markets_closed_at_the_clock={closed:?}");
    for underlying in &named {
        quote_all(&mut h, &[*underlying]);
        let events = h.operate(AdminCommand::SetBinaryVol(VolChange { underlying: *underlying, level_bps: LEVEL }));
        assert_eq!(events.first(), Some(&Event::AdminApplied), "{underlying}: {events:?}");
        h.advance(MIN_SET_INTERVAL_MS);
    }
    let strikes: Vec<MarketId> =
        h.engine.markets().values().filter(|m| m.spec.binary.is_some()).map(|m| m.spec.id).collect();
    println!(
        "GUEST state markets={} strikes={} (the engine lists at most {}) underlyings={}",
        markets.len(),
        strikes.len(),
        engine_core::binary::MAX_LISTED,
        named.len()
    );
    quote_all(&mut h, &markets);

    // A notice on every market raising each margin band and each spread rate by one step, from seven days on.
    let due = h.ts + NOTICE_MS;
    for id in &markets {
        let spec = &h.engine.markets()[id].spec;
        let notice = ListingNotice {
            margin_tiers: Some(
                spec.margin_tiers.iter().cloned().map(|t| engine_core::market::Tier { bps: t.bps + 1, ..t }).collect(),
            ),
            spread_tiers: None,
            markup_bps: None,
            weekend_margin_bps: None,
            price_rules: None,
            effective_at: due,
            min_level_distance_bps: None,
            contracts: None,
            guaranteed_stop: None,
        };
        let events = h.operate(AdminCommand::AnnounceListing { market: *id, notice });
        assert_eq!(events.last(), Some(&Event::AdminApplied), "market {id}: {events:?}");
    }
    let open: Vec<MarketId> = markets.iter().copied().filter(|id| h.engine.markets()[id].open).collect();
    println!("GUEST state open_markets={}", open.len());
    State { h, max_orders, open, strikes }
}

/// `template` listed as `id` with every collection at its cap but its calendar and contracts, quoted in sources named
/// at their cap, financed on the benchmark `benchmark` at its.
fn at_caps(template: &MarketSpec, id: MarketId, benchmark: &str, ceiling: i64) -> MarketSpec {
    let mut financing = template.financing.clone();
    financing.benchmark = benchmark.to_owned();
    MarketSpec {
        id,
        symbol: format!("{:Z<width$}{id:04}", "CAP", width = engine_core::bounds::MAX_SYMBOL_BYTES - 4),
        margin_tiers: margin_bands(MAX_MARGIN_BANDS),
        spread_tiers: spread_bands(MAX_SPREAD_BANDS),
        financing,
        markout_floor_bps: Some(f("1")),
        min_level_distance_bps: Some(ceiling),
        max_slippage_bps: 10_000,
        ..template.clone()
    }
}

/// BTC's binary terms for `market`.
fn terms(market: MarketId) -> BinaryUnderlying {
    let btc = crate::common::binaries::params().underlying(BTC).expect("the parameters name BTC").clone();
    let mut terms = BinaryUnderlying { market, ..btc };
    for expiry in &mut terms.expiries {
        expiry.ladder_half_length_sd_bps = match expiry.kind {
            ExpiryKind::Daily => DAILY_HALF_BPS,
            ExpiryKind::Weekly => WEEKLY_HALF_BPS,
        };
    }
    terms
}

/// The first Monday 00:15 in New York at or after `ts`, when every market's calendar is open.
fn open_after(ts: Millis) -> Millis {
    let mut day = New_York.timestamp_millis_opt(ts).unwrap().date_naive();
    loop {
        let open =
            New_York.from_local_datetime(&day.and_hms_opt(0, 15, 0).unwrap()).single().unwrap().timestamp_millis();
        if day.weekday() == Weekday::Mon && open >= ts {
            return open;
        }
        day = day.succ_opt().unwrap();
    }
}

/// Quotes every market in `markets` at `MID` from `MAX_QUOTE_SOURCES` sources, and the next contract of a market priced
/// from futures from as many, at the clock. Returns the markets whose quotes were refused for the clock being outside
/// their hours.
pub fn quote_all(h: &mut Harness, markets: &[MarketId]) -> Vec<MarketId> {
    let mut closed = Vec::new();
    for id in markets {
        let (front, next) = {
            let market = &h.engine.markets()[id];
            // The contract the market prices from, which a roll moves on once the next one's quotes are in.
            let front = market.futures.as_ref().map(|futures| futures.contract.clone());
            (front, market.next_contract().map(|c| c.contract.clone()))
        };
        for contract in [front, next] {
            if contract.is_none() && !h.engine.markets()[id].spec.contracts.is_empty() {
                continue;
            }
            let quotes = (0..MAX_QUOTE_SOURCES)
                .map(|n| SourceQuote {
                    source: format!("{:V<width$}{n:03}", "SRC", width = engine_core::bounds::MAX_SOURCE_NAME_BYTES - 3),
                    mid: f(MID),
                    ts: h.ts,
                    contract: contract.clone(),
                })
                .collect();
            let events = h.cmd(Command::Prices { market: *id, quotes });
            let rejected = |reason: &str| {
                events.iter().any(|e| matches!(e, Event::PricesRejected { reason: r, .. } if r.contains(reason)))
            };
            if rejected("outside one open session") {
                closed.push(*id);
                break;
            }
            assert!(!rejected(""), "{id}: {events:?}");
        }
    }
    closed
}
