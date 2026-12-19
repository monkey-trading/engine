//! The size caps from `V114`: a listing at every cap applies through `Engine::apply` and parameters at every cap pass
//! the caps, and a listing, the parameters, a notice or a vote past any cap is refused with a reason naming the cap
//! and echoing none of it; a price, a benchmark, a reference and a corporate action's id past theirs are refused the
//! same way; before `V114` the same listing applies.

mod common;

use chrono::{Duration, NaiveDate, TimeZone, Utc};
use common::toxicity::v54_params;
use common::weekend::globex;
use common::{AAPL, BTC, Harness, f};
use engine_core::bounds::{
    MAX_BENCHMARK_NAME_BYTES, MAX_CLOSED_DATES, MAX_CONTRACT_CODE_BYTES, MAX_DATED_CLOSURES, MAX_FUTURES_CONTRACTS,
    MAX_MARGIN_BANDS, MAX_SPECIAL_SESSIONS, MAX_SPREAD_BANDS, MAX_SYMBOL_BYTES, MAX_WEEKLY_WINDOWS,
};
use engine_core::command::{AdminCommand, Command};
use engine_core::event::Event;
use engine_core::futures::FuturesContract;
use engine_core::market::{MarketSpec, Tier};
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::session::{Period, Schedule, Window};
use engine_core::spread_tier::SpreadTier;
use engine_core::types::MarketId;

#[path = "size_caps/inputs.rs"]
mod inputs;
#[path = "size_caps/params.rs"]
mod params;
#[path = "size_caps/relayout.rs"]
mod relayout;
#[path = "size_caps/state.rs"]
mod state;

/// The market the listings take.
const LISTED: MarketId = 40;

#[test]
fn a_listing_at_every_cap_lists() {
    let mut h = harness(ProtocolVersion::LATEST);
    let spec = at_caps(&h);
    ready(&mut h, &spec);
    assert_eq!(h.operate(AdminCommand::UpsertMarket(spec.clone())), [Event::AdminApplied]);
    assert_eq!(h.engine.markets()[&LISTED].spec, spec);
}

#[test]
fn a_listing_past_any_cap_is_refused_naming_it() {
    let mut h = harness(ProtocolVersion::LATEST);
    let spec = at_caps(&h);
    ready(&mut h, &spec);
    for (past, reason) in past_caps(&spec) {
        let events = h.operate(AdminCommand::UpsertMarket(past));
        assert_eq!(events, [Event::AdminRejected { reason: reason.clone() }]);
        assert!(!h.engine.markets().contains_key(&LISTED), "{reason}");
    }
}

#[test]
fn a_listing_past_a_cap_applies_before_v114() {
    let mut h = harness(ProtocolVersion::V113);
    let spec = MarketSpec { symbol: "S".repeat(MAX_SYMBOL_BYTES + 1), ..at_caps(&h) };
    ready(&mut h, &spec);
    assert_eq!(h.operate(AdminCommand::UpsertMarket(spec)), [Event::AdminApplied]);
}

#[test]
fn a_refusal_names_the_cap_and_none_of_the_string() {
    let mut h = harness(ProtocolVersion::LATEST);
    let symbol = format!("ECHO{}", "X".repeat(4_000));
    let events = h.operate(AdminCommand::UpsertMarket(MarketSpec { symbol: symbol.clone(), ..at_caps(&h) }));
    let encoded = serde_json::to_string(&events).unwrap();
    assert!(!encoded.contains("ECHO"), "the refusal echoes the symbol: {encoded}");
    assert_eq!(events, [Event::AdminRejected { reason: format!("the symbol is over {MAX_SYMBOL_BYTES} bytes") }]);
}

// ── Helpers ──

/// A log at `version`, which its genesis activates, with BTC-USD, AAPL and the futures markets the weekend harness
/// lists.
fn harness(version: ProtocolVersion) -> Harness {
    common::weekend::genesis_with(version, globex(vec![]), 0, 0, v54_params())
}

/// Adopts `LISTED`'s close-spread ceiling, binding its first listing to `listing`, waits out its notice, and rates the
/// benchmark the listing names, so `LISTED` can list.
fn ready(h: &mut Harness, listing: &MarketSpec) {
    let ceiling = h.engine.close_spread_ceilings().expect("adopted at genesis")[&AAPL];
    let adoption = AdminCommand::AdoptCloseSpreadCeiling {
        market: LISTED,
        max_close_spread_bps: ceiling,
        effective_at: h.ts + NOTICE_MS,
        listing: Some(listing.clone()),
    };
    assert_eq!(h.operate(adoption), [Event::AdminApplied]);
    h.advance(NOTICE_MS + 1);
    while h.engine.catch_up_pending(h.ts) {
        h.cmd(Command::Tick);
    }
    h.cmd(Command::Tick);
    let benchmark = listing.financing.benchmark.clone();
    assert_eq!(h.operate(AdminCommand::SetBenchmarkRate { benchmark, annual_bps: 430 }), [Event::AdminApplied]);
}

/// A listing at every cap: `LISTED`, a copy of AAPL with each listing collection and string at its cap, priced from
/// futures contracts.
fn at_caps(h: &Harness) -> MarketSpec {
    let aapl = h.engine.markets()[&AAPL].spec.clone();
    let mut financing = h.engine.markets()[&BTC].spec.financing.clone();
    financing.benchmark = format!("{:B<width$}", "SOFR", width = MAX_BENCHMARK_NAME_BYTES);
    MarketSpec {
        id: LISTED,
        symbol: format!("{:Z<width$}", "CAP", width = MAX_SYMBOL_BYTES),
        schedule: calendar_at_caps(),
        margin_tiers: margin_bands(MAX_MARGIN_BANDS),
        spread_tiers: spread_bands(MAX_SPREAD_BANDS),
        contracts: contracts(MAX_FUTURES_CONTRACTS),
        financing,
        ..aapl
    }
}

/// Each listing past one cap, with the reason it is refused for.
fn past_caps(spec: &MarketSpec) -> Vec<(MarketSpec, String)> {
    let weekly = |change: fn(&mut Schedule)| {
        let mut schedule = spec.schedule.clone();
        change(&mut schedule);
        MarketSpec { schedule, ..spec.clone() }
    };
    let mut financing = spec.financing.clone();
    financing.benchmark.push('B');
    let mut code = spec.contracts.clone();
    code[0].contract.push('Z');
    vec![
        (
            MarketSpec { symbol: format!("{}Z", spec.symbol), ..spec.clone() },
            format!("the symbol is over {MAX_SYMBOL_BYTES} bytes"),
        ),
        (
            weekly(|s| {
                let first = windows(s)[0];
                windows(s).push(first)
            }),
            format!("more than {MAX_WEEKLY_WINDOWS} weekly windows"),
        ),
        (
            weekly(|s| {
                let first = closed(s)[0];
                closed(s).push(first)
            }),
            format!("more than {MAX_CLOSED_DATES} closed dates"),
        ),
        (
            weekly(|s| {
                let first = closures(s)[0];
                closures(s).push(first)
            }),
            format!("more than {MAX_DATED_CLOSURES} dated closures"),
        ),
        (
            weekly(|s| {
                let first = specials(s)[0];
                specials(s).push(first)
            }),
            format!("more than {MAX_SPECIAL_SESSIONS} special sessions"),
        ),
        (
            MarketSpec { margin_tiers: margin_bands(MAX_MARGIN_BANDS + 1), ..spec.clone() },
            format!("more than {MAX_MARGIN_BANDS} margin bands"),
        ),
        (
            MarketSpec { spread_tiers: spread_bands(MAX_SPREAD_BANDS + 1), ..spec.clone() },
            format!("more than {MAX_SPREAD_BANDS} spread bands"),
        ),
        (
            MarketSpec { contracts: contracts(MAX_FUTURES_CONTRACTS + 1), ..spec.clone() },
            format!("more than {MAX_FUTURES_CONTRACTS} futures contracts"),
        ),
        (
            MarketSpec { contracts: code, ..spec.clone() },
            format!("a futures contract's code is over {MAX_CONTRACT_CODE_BYTES} bytes"),
        ),
        (
            MarketSpec { financing, ..spec.clone() },
            format!("the financing benchmark's name is over {MAX_BENCHMARK_NAME_BYTES} bytes"),
        ),
    ]
}

/// A New York calendar with every collection at its cap: 30-minute windows from Monday 00:00, closed dates in 2027,
/// a closure inside each open window of the weeks that follow, and special sessions on Sundays.
fn calendar_at_caps() -> Schedule {
    let week =
        |n: u32, h: u32, m: u32| format!("{} {h:02}:{m:02}", ["Mon", "Tue", "Wed", "Thu", "Fri"][n as usize % 5]);
    let windows = (0..MAX_WEEKLY_WINDOWS as u32)
        .map(|n| {
            let (open, close) = (week(n, n / 5, 0), week(n, n / 5, 30));
            Window { open: open.parse().unwrap(), close: close.parse().unwrap() }
        })
        .collect();
    let first = NaiveDate::from_ymd_opt(2027, 1, 4).unwrap();
    let closed_dates = (0..MAX_CLOSED_DATES as i64).map(|n| first + Duration::days(n * 7 + 1)).collect();
    // Mondays in 2028 and 2029, at 00:00 to 00:10, inside Monday's first window.
    let monday = NaiveDate::from_ymd_opt(2028, 1, 3).unwrap();
    let closures = (0..MAX_DATED_CLOSURES as i64)
        .map(|n| {
            let day = monday + Duration::weeks(n);
            Period { from: day.and_hms_opt(0, 0, 0).unwrap(), to: day.and_hms_opt(0, 10, 0).unwrap() }
        })
        .collect();
    let sunday = NaiveDate::from_ymd_opt(2027, 1, 3).unwrap();
    let special_sessions = (0..MAX_SPECIAL_SESSIONS as i64)
        .map(|n| {
            let day = sunday + Duration::weeks(n);
            Period { from: day.and_hms_opt(12, 0, 0).unwrap(), to: day.and_hms_opt(13, 0, 0).unwrap() }
        })
        .collect();
    Schedule::Weekly { tz: chrono_tz::America::New_York, windows, closed_dates, closures, special_sessions }
}

/// `count` margin bands, each $1M wide, the last unbounded.
fn margin_bands(count: usize) -> Vec<Tier> {
    (1..=count as i64)
        .map(|n| Tier { up_to: (n < count as i64).then(|| f(&format!("{n}000000"))), bps: 2_000 + n })
        .collect()
}

/// `count` spread bands in tenths of a bp, each $1M wide, the last unbounded.
fn spread_bands(count: usize) -> Vec<SpreadTier> {
    common::spreads::tenths(
        &(1..=count as i64).map(|n| ((n < count as i64).then_some(n * 1_000_000), 10 + n)).collect::<Vec<_>>(),
    )
}

/// `count` futures contracts rolling a month apart from 2026, each code at its cap.
fn contracts(count: usize) -> Vec<FuturesContract> {
    (0..count)
        .map(|n| FuturesContract {
            contract: format!("{:C<width$}{n:03}", "CAP", width = MAX_CONTRACT_CODE_BYTES - 3),
            from: Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap() + Duration::days(30 * n as i64),
        })
        .collect()
}

fn windows(schedule: &mut Schedule) -> &mut Vec<Window> {
    let Schedule::Weekly { windows, .. } = schedule else { panic!("a weekly calendar") };
    windows
}

fn closed(schedule: &mut Schedule) -> &mut Vec<NaiveDate> {
    let Schedule::Weekly { closed_dates, .. } = schedule else { panic!("a weekly calendar") };
    closed_dates
}

fn closures(schedule: &mut Schedule) -> &mut Vec<Period> {
    let Schedule::Weekly { closures, .. } = schedule else { panic!("a weekly calendar") };
    closures
}

fn specials(schedule: &mut Schedule) -> &mut Vec<Period> {
    let Schedule::Weekly { special_sessions, .. } = schedule else { panic!("a weekly calendar") };
    special_sessions
}
