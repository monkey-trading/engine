//! The financing series: what the clients of each market net-paid at the rollovers, from the rows a rollover derives
//! (from `V80`) or the `Financing` events it logged before, and where its data begins.

use engine_core::command::Command;
use engine_core::event::Event;
use engine_core::financing::{ChargesTree, FinancingRow};
use engine_core::types::{AccountId, MarketId, Millis, Side};
use serde_json::Value;

use crate::history::derived::Derived;
use crate::stats::SeriesQuery;
use crate::stats::tests::{BTC, Rig, T0, TRADER};
use crate::test_support::{LOADED_WAIT, stats};

const ETH: MarketId = 2;
const DAY: Millis = 86_400_000;

fn row(account: u8, market: MarketId, amount: &str) -> FinancingRow {
    FinancingRow { account: AccountId([account; 20]), market, amount: amount.parse().unwrap() }
}

/// The aggregate event a rollover at `at` over `rows` logs.
fn aggregate(at: Millis, rows: &[FinancingRow]) -> Event {
    let accounts = rows.iter().map(|row| row.account).collect::<std::collections::BTreeSet<_>>().len() as u64;
    let net = rows.iter().map(|row| row.amount).sum();
    Event::FinancingApplied {
        at,
        span: DAY,
        positions: rows.len() as u64,
        accounts,
        net,
        root: ChargesTree::new(rows).root(),
    }
}

/// The series page of `market`'s financing at `resolution`.
fn page(rig: &Rig, market: Option<MarketId>, resolution: &str) -> Result<Value, String> {
    let query = SeriesQuery {
        metric: "financing".into(),
        market,
        resolution: resolution.into(),
        from_ms: None,
        to_ms: None,
        limit: None,
    };
    let rows = rig.stats.series(&rig.engine, &query)?;
    Ok(serde_json::to_value(rows.finish()).unwrap())
}

fn values(page: &Value) -> Vec<(i64, String)> {
    page["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| (entry["ts"].as_i64().unwrap(), entry["value"].as_str().unwrap().to_owned()))
        .collect()
}

/// A rollover's derived rows are summed by market at the rollover's time: charges to longs add, the credit a short
/// receives subtracts, and a market the rollover did not charge has no entry.
#[test]
fn a_rollover_sums_each_markets_charges_at_its_time() {
    let rig = Rig::new();
    let at = T0 + DAY;
    let rows = [row(1, BTC, "12.5"), row(2, BTC, "-4.25"), row(1, ETH, "3"), row(3, BTC, "0.000000001")];
    let events = [aggregate(at, &rows)];
    let derived = Derived::of(1, &events, rows.to_vec().into()).unwrap().expect("rows");
    rig.stats.observe_derived(&rig.engine, T0 + DAY + 3_600_000, &events, Some(&derived));

    let btc = page(&rig, Some(BTC), "1d").unwrap();
    assert_eq!(values(&btc), [(T0 - T0 % DAY + DAY, "8.250000001".to_owned())], "{btc}");
    assert_eq!(btc["kind"], "flow");
    assert_eq!(btc["unit"], "usd");
    let eth = page(&rig, Some(ETH), "1h").unwrap();
    assert_eq!(values(&eth), [(at - at % 3_600_000, "3".to_owned())], "{eth}");
}

/// A catch-up command's rollovers each land at their own time, and rollovers that share a bucket add.
#[test]
fn a_catch_up_lands_each_rollover_at_its_own_time_and_rollovers_in_a_bucket_add() {
    let rig = Rig::new();
    let first = [row(1, BTC, "10")];
    let second = [row(1, BTC, "-3"), row(2, BTC, "1")];
    let events = [aggregate(T0 + DAY, &first), Event::AdminApplied, aggregate(T0 + 2 * DAY, &second)];
    let derived = Derived::of(1, &events, [first.to_vec(), second.to_vec()].concat().into()).unwrap().expect("rows");
    rig.stats.observe_derived(&rig.engine, T0 + 2 * DAY + 5, &events, Some(&derived));
    let hourly = values(&page(&rig, Some(BTC), "1h").unwrap());
    assert_eq!(hourly.len(), 2);
    assert_eq!((hourly[0].1.as_str(), hourly[1].1.as_str()), ("10", "-2"));
    assert_eq!(hourly[1].0 - hourly[0].0, DAY);

    // Two rollovers within one hour, as a later command's, are one bucket's sum.
    let (third, fourth) = ([row(1, BTC, "1.5")], [row(2, BTC, "0.25")]);
    let events = [aggregate(T0 + 3 * DAY, &third), aggregate(T0 + 3 * DAY + 60_000, &fourth)];
    let derived = Derived::of(2, &events, [third.to_vec(), fourth.to_vec()].concat().into()).unwrap().expect("rows");
    rig.stats.observe_derived(&rig.engine, T0 + 3 * DAY + 60_000, &events, Some(&derived));
    let hourly = values(&page(&rig, Some(BTC), "1h").unwrap());
    assert_eq!(hourly.len(), 3);
    assert_eq!(hourly[2].1, "1.75");
}

/// A rollover before `V80` logs a `Financing` event per position, which the series sums as the rows do.
#[test]
fn the_financing_events_before_v80_are_summed_at_the_commands_time() {
    let rig = Rig::new();
    let events: Vec<Event> =
        [row(1, BTC, "2"), row(2, BTC, "5"), row(1, ETH, "-1")].iter().map(FinancingRow::event).collect();
    rig.stats.observe(&rig.engine, T0 + DAY, &events);
    assert_eq!(values(&page(&rig, Some(BTC), "1d").unwrap()).pop().unwrap().1, "7");
    assert_eq!(values(&page(&rig, Some(ETH), "1d").unwrap()).pop().unwrap().1, "-1");
}

/// A command that applies no rollover adds nothing, and the metric needs one listed market.
#[test]
fn the_series_needs_a_listed_market_and_a_rollover_to_hold_anything() {
    let mut rig = Rig::new();
    rig.trade(T0 + 1_000, TRADER, Side::Buy, 1);
    assert!(values(&page(&rig, Some(BTC), "1d").unwrap()).is_empty());
    assert_eq!(page(&rig, None, "1d").unwrap_err(), "financing needs a market");
    assert!(page(&rig, Some(9_999), "1d").unwrap_err().contains("not listed"));
}

/// The series, and where it begins, survive a daily snapshot's encoding.
#[test]
fn a_restored_record_holds_the_series_and_where_it_began() {
    let rig = Rig::new();
    let rows = [row(1, BTC, "6")];
    let events = [aggregate(T0 + DAY, &rows)];
    let derived = Derived::of(1, &events, rows.to_vec().into()).unwrap().expect("rows");
    rig.stats.observe_derived(&rig.engine, T0 + DAY, &events, Some(&derived));
    let record = rig.stats.capture().wait(LOADED_WAIT).expect("no scan is in flight");
    let restored = stats();
    restored.restore(serde_json::from_str(&serde_json::to_string(&record).unwrap()).unwrap());
    assert_eq!(restored.dump(), rig.stats.dump());
}

/// A snapshot an older build wrote carries no financing series, so the series begins at the first command recorded
/// after it, while the record's other series still begin where they did.
#[test]
fn a_snapshot_from_an_older_build_begins_the_series_after_it() {
    let mut rig = Rig::new();
    rig.trade(T0 + 1_000, TRADER, Side::Buy, 1);
    let record = rig.stats.capture().wait(LOADED_WAIT).expect("no scan is in flight");
    let mut encoded: Value = serde_json::to_value(&record).unwrap();
    assert!(encoded.as_object_mut().unwrap().remove("financing_begin").is_some());
    let restored = stats();
    restored.restore(serde_json::from_value(encoded).unwrap());
    let mut resumed = Rig { engine: rig.engine, stats: restored };
    let seq = resumed.engine.last_seq().unwrap() + 1;
    resumed.apply(T0 + 2_000, Command::Tick);

    let page = page(&resumed, Some(BTC), "1d").unwrap();
    assert_eq!((page["begins_seq"].as_u64(), page["from_genesis"].as_bool()), (Some(seq), Some(false)), "{page}");
    let other = serde_json::to_value(
        resumed
            .stats
            .series(
                &resumed.engine,
                &SeriesQuery {
                    metric: "volume".into(),
                    market: Some(BTC),
                    resolution: "1d".into(),
                    from_ms: None,
                    to_ms: None,
                    limit: None,
                },
            )
            .unwrap()
            .finish(),
    )
    .unwrap();
    assert_eq!(other["begins_seq"].as_u64(), Some(0), "the record's own beginning is kept: {other}");
}

/// A record that sees every command from the first begins the series with it.
#[test]
fn a_record_from_genesis_begins_the_series_at_genesis() {
    let rig = Rig::new();
    let page = page(&rig, Some(BTC), "1d").unwrap();
    assert_eq!((page["begins_seq"].as_u64(), page["from_genesis"].as_bool()), (Some(0), Some(true)), "{page}");
}
