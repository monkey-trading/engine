//! A listing's collections at their size caps (`engine_core::bounds`), which the size-cap tests and the guest's budget
//! measurement list markets at.

use std::collections::BTreeMap;

use chrono::{Duration, NaiveDate, TimeZone, Utc};
use engine_core::bounds::{
    MAX_CLOSED_DATES, MAX_CONTRACT_CODE_BYTES, MAX_DATED_CLOSURES, MAX_QUOTE_SOURCES, MAX_SOURCE_NAME_BYTES,
    MAX_SPECIAL_SESSIONS, MAX_SYMBOL_BYTES, MAX_WEEKLY_WINDOWS,
};
use engine_core::futures::FuturesContract;
use engine_core::market::{ListedSource, Tier};
use engine_core::session::{Period, Schedule, Window};
use engine_core::spread_tier::SpreadTier;

use super::f;

/// A New York calendar with every collection at its cap: 30-minute windows from Monday 00:00, closed dates in 2027,
/// a closure inside each open window of the weeks that follow, and special sessions on Sundays.
pub fn calendar_at_caps() -> Schedule {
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
pub fn margin_bands(count: usize) -> Vec<Tier> {
    (1..=count as i64)
        .map(|n| Tier { up_to: (n < count as i64).then(|| f(&format!("{n}000000"))), bps: 2_000 + n })
        .collect()
}

/// `count` spread bands in tenths of a bp, each $1M wide, the last unbounded.
pub fn spread_bands(count: usize) -> Vec<SpreadTier> {
    super::spreads::tenths(
        &(1..=count as i64).map(|n| ((n < count as i64).then_some(n * 1_000_000), 10 + n)).collect::<Vec<_>>(),
    )
}

/// `count` futures contracts rolling a month apart from 2026, each code at its cap.
pub fn contracts(count: usize) -> Vec<FuturesContract> {
    (0..count)
        .map(|n| FuturesContract {
            contract: format!("{:C<width$}{n:03}", "CAP", width = MAX_CONTRACT_CODE_BYTES - 3),
            from: Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap() + Duration::days(30 * n as i64),
        })
        .collect()
}

/// The name of the `n`th source, at its cap.
pub fn source_name(n: usize) -> String {
    format!("{:V<width$}{n:03}", "SRC", width = MAX_SOURCE_NAME_BYTES - 3)
}

/// `MAX_QUOTE_SOURCES` sources named by `source_name`, each product at its cap, each mapping every one of `contracts`
/// to a symbol at its cap.
pub fn sources(contracts: &[FuturesContract]) -> Vec<ListedSource> {
    let symbol = |code: &str| format!("{code:Y<width$}", width = MAX_SYMBOL_BYTES);
    let map: BTreeMap<String, String> =
        contracts.iter().map(|listed| (listed.contract.clone(), symbol(&listed.contract))).collect();
    (0..MAX_QUOTE_SOURCES)
        .map(|n| ListedSource {
            name: source_name(n),
            product: format!("{n:P<width$}", width = MAX_SYMBOL_BYTES),
            contracts: map.clone(),
        })
        .collect()
}
