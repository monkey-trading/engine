//! The corporate timeline as micro-steps: the pending actions read one a unit, each boundary a task, a capture, a
//! dividend's checks and payments and a split's checks and scaling one holder a unit, a weekend gap's close-outs one
//! candidate a unit and a rollover one account a unit. Each case replays whole and unit by unit to the same events and
//! root, and no unit reads more with more holders.

use engine_core::command::{Command, OrderKind};
use engine_core::corporate::MAX_CATCH_UP_BOUNDARIES;
use engine_core::event::Event;
use engine_core::machine::Phase;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{Millis, Side};

use crate::common::close_spread::{reduce, rest, trade};
use crate::common::levels::{open_with, trailing};
use crate::common::micro::{Stepped, largest_by_collection, replay_both_ways, replayed};
use crate::common::toxicity::v54_params;
use crate::common::weekend::{OIL, OIL_WEEKEND_BPS, chicago, client, genesis_with, globex};
use crate::common::{AAPL, Harness, f, ny};
use crate::snapshots::{
    both_ways, dividend, ex_open, friday_close, genesis, holders, next_ex_open, next_friday_close, numbered, onboard,
    schedule, split,
};
use crate::tampered::{Case, refused};
use crate::walks::mid_walk;

const HOUR_MS: Millis = 3_600_000;
/// An amount past the bound a walk's running total keeps to, an eighth of `Fixed`'s range: 3e28 units.
const PAST_BOUND: &str = "30000000000000000000000000000";

#[test]
fn a_capture_a_dividend_and_a_split_take_one_holder_a_unit_whatever_the_holders() {
    let small = corporate(3);
    let large = corporate(12);
    let names = ["the dividend's capture", "the dividend", "the split's capture", "the split"];
    for ((name, small), large) in names.iter().zip(&small).zip(&large) {
        assert_eq!(
            small.largest_read,
            large.largest_read,
            "{name}: a unit's reads grow with the holders: {} against {}",
            largest_by_collection(small),
            largest_by_collection(large)
        );
    }
    // A capture takes each holder a unit; a dividend checks and pays each; a split checks and scales each holder and
    // the resting order's owner, checks and scales each markout, and takes each holder's leaf.
    let timeline = |stepped: &Stepped| stepped.phases.iter().filter(|phase| **phase == Phase::Timeline).count();
    let [capture, paid, split_capture, scaled] = &large;
    assert!(timeline(capture) >= 12, "{} units", timeline(capture));
    assert!(timeline(paid) >= 2 * 12, "{} units", timeline(paid));
    assert!(timeline(split_capture) >= 12, "{} units", timeline(split_capture));
    assert!(timeline(scaled) >= 3 * 12 + 2, "{} units", timeline(scaled));
}

#[test]
fn a_weekend_gap_closes_out_one_candidate_a_unit_whatever_the_candidates() {
    let (small, small_closed) = weekend(3);
    let (large, large_closed) = weekend(12);
    assert_eq!((small_closed, large_closed), (3, 12));
    assert_eq!(
        small.largest_read,
        large.largest_read,
        "a unit's reads grow with the candidates: {} against {}",
        largest_by_collection(&small),
        largest_by_collection(&large)
    );
}

#[test]
fn a_rollover_charges_one_account_a_unit_whatever_the_accounts() {
    let small = rollover(3);
    let large = rollover(12);
    assert_eq!(
        small.largest_read,
        large.largest_read,
        "a unit's reads grow with the accounts: {} against {}",
        largest_by_collection(&small),
        largest_by_collection(&large)
    );
    // Each account is charged a unit, then visited by the rollover's close-out check a unit.
    let units = |stepped: &Stepped| stepped.phases.iter().filter(|phase| **phase == Phase::Timeline).count();
    assert!(units(&large) >= 2 * 12, "{} units", units(&large));
}

/// A timeline, boundary, capture, dividend or split that names a place, time or value no unit takes is refused
/// before it changes anything, and the continuation it was taken from resumes.
#[test]
fn a_continuation_whose_timeline_walks_no_unit_resumes_from_is_refused() {
    // The dividend's open caught up an hour late, so its boundary is not the command's stamp.
    let log = corporate_log(3, [friday_close(), ex_open() + HOUR_MS, next_friday_close(), next_ex_open()]);
    let ticks: Vec<usize> = (0..log.len()).filter(|at| matches!(log[*at].cmd, Command::Tick)).collect();
    let through = |tick: usize| &log[..=ticks[ticks.len() - 4 + tick]];

    // The search for the dividend's capture boundary, having read the dividend and not the split.
    let (mut engine, input, taken) = mid_walk(through(0), "timeline");
    let discover = |value: &mut serde_json::Value| value["program"]["work"][0]["timeline"]["stage"]["discover"].clone();
    assert_eq!(discover(&mut taken.clone())["due"], serde_json::json!(["cash"]), "{taken}");
    let mut past = taken["program"]["work"][0].clone();
    past["timeline"]["walked"] = (MAX_CATCH_UP_BOUNDARIES as u64 + 1).into();
    let cases: [Case; 4] = [
        ("an earliest boundary none of its due actions is at", &|value| {
            value["program"]["work"][0]["timeline"]["stage"]["discover"]["earliest"] = i64::MIN.into()
        }),
        ("a due action not at its earliest boundary", &|value| {
            value["program"]["work"][0]["timeline"]["stage"]["discover"]["due"] = serde_json::json!(["two-for-one"])
        }),
        ("an earliest boundary with no action due", &|value| {
            value["program"]["work"][0]["timeline"]["stage"]["discover"]["due"] = serde_json::json!([])
        }),
        ("a timeline past its bound", &|value| value["program"]["work"] = serde_json::json!([past.clone()])),
    ];
    refused(&mut engine, &input, &taken, &cases);
    let level = engine.params().expect("set").closeout_level_bps;
    let check = serde_json::json!({ "filled_check": { "accounts": [], "at": 0, "level_bps": level } });
    let cases: [Case; 1] = [("a filled-account check under a timeline not deferred", &|value| {
        value["program"]["work"].as_array_mut().expect("work").push(check.clone())
    })];
    refused(&mut engine, &input, &taken, &cases);

    // The dividend's check, under its boundary and the timeline.
    let (mut engine, input, taken) = mid_walk(through(1), "dividend");
    let boundary = taken["program"]["work"][1]["boundary"].clone();
    assert_eq!(boundary["last"], serde_json::Value::Null, "{boundary}");
    let at = boundary["at"].as_i64().expect("the boundary's time");
    let timeline = taken["program"]["work"][0].clone();
    let cases: [Case; 6] = [
        ("a dividend's value past the bound", &|value| {
            value["program"]["work"][2]["dividend"]["stage"]["check"]["gross"] = PAST_BOUND.into()
        }),
        ("a dividend walk of the split", &|value| value["program"]["work"][2]["dividend"]["id"] = "two-for-one".into()),
        ("a boundary waiting on another action's opening", &|value| {
            value["program"]["work"][1]["boundary"]["openings"][0] = "another".into()
        }),
        ("a boundary at another time than the engine's", &|value| {
            value["program"]["work"][1]["boundary"]["at"] = (at - 1).into()
        }),
        ("a timeline on top waiting for its boundary", &|value| {
            value["program"]["work"] = serde_json::json!([timeline])
        }),
        ("a timeline to another stamp than the command's", &|value| {
            value["program"]["work"][0]["timeline"]["target"] = (input.sequenced().ts + 1).into()
        }),
    ];
    refused(&mut engine, &input, &taken, &cases);

    // The dividend's capture, and the split's scaling.
    let (mut engine, input, taken) = mid_walk(through(0), "capture");
    let cases: [Case; 3] = [
        ("a capture of another market", &|value| value["program"]["work"][2]["capture"]["market"] = 99.into()),
        ("a capture on top before its first step", &|value| {
            value["program"]["work"][2]["capture"]["begun"] = false.into()
        }),
        ("a capture of an action its boundary does not take", &|value| {
            value["program"]["work"][2]["capture"]["id"] = "two-for-one".into()
        }),
    ];
    refused(&mut engine, &input, &taken, &cases);
    let (mut engine, input, taken) = mid_walk(through(3), "split");
    let cases: [Case; 3] = [
        ("a split walk of no pending action", &|value| value["program"]["work"][2]["split"]["id"] = "gone".into()),
        ("a split walk of a dividend its boundary opens", &|value| {
            value["program"]["work"][1]["boundary"]["openings"][0] = "later".into();
            value["program"]["work"][2]["split"]["id"] = "later".into();
        }),
        ("a boundary waiting on another opening's split", &|value| {
            value["program"]["work"][1]["boundary"]["openings"][0] = "later".into()
        }),
    ];
    refused(&mut engine, &input, &taken, &cases);
}

/// A rollover whose frontier its count does not give, at another time than the one due, or whose net is past the
/// bound, is refused, as is one outside the phases that run it.
#[test]
fn a_continuation_whose_rollover_no_unit_resumes_from_is_refused() {
    let mut h = weekend_book();
    for seed in 10..13 {
        let holder = client(&mut h, seed, "100000");
        trade(&mut h, &holder, OIL, Side::Buy, "10", "70");
    }
    let at = h.engine.next_rollover().expect("a rollover is scheduled");
    h.advance_to(at);
    h.cmd(Command::Tick);
    let (mut engine, input, taken) = mid_walk(&h.log, "rollover");
    let top = taken["program"]["work"].as_array().expect("work").len() - 1;
    let cases: [Case; 4] = [
        ("a frontier its count does not give", &|value| {
            let charge = &mut value["program"]["work"][top]["rollover"]["stage"]["charge"];
            let first = charge["frontier"][0].clone();
            charge["frontier"].as_array_mut().expect("a frontier").push(first);
        }),
        ("a rollover at another time than the one due", &|value| {
            value["program"]["work"][top]["rollover"]["at"] = (at + 1).into()
        }),
        ("a net past the bound", &|value| {
            value["program"]["work"][top]["rollover"]["stage"]["charge"]["net"] = PAST_BOUND.into()
        }),
        ("a rollover in a phase that starts none", &|value| value["program"]["frames"][0]["phase"] = "dispatch".into()),
    ];
    refused(&mut engine, &input, &taken, &cases);
    // Its close-out check, which only its last stage calls.
    let (mut engine, input, taken) = mid_walk(&h.log, "closeouts");
    let top = taken["program"]["work"].as_array().expect("work").len() - 2;
    assert_eq!(taken["program"]["work"][top]["rollover"]["stage"], "closeouts", "{taken}");
    let cases: [Case; 1] = [("a close-out check under a rollover still charging", &|value| {
        value["program"]["work"][top]["rollover"]["stage"] = serde_json::json!({ "charge": {} })
    })];
    refused(&mut engine, &input, &taken, &cases);
}

/// A weekend gap's close-outs at another time than their boundary's, and a rollover nested at another time, are
/// refused.
#[test]
fn a_continuation_whose_boundary_walks_another_time_is_refused() {
    let (_, closed) = weekend(3);
    assert_eq!(closed, 3);
    let log = weekend_log(3);
    let (mut engine, input, taken) = mid_walk(&log, "closeouts");
    let at = taken["program"]["work"][1]["boundary"]["at"].as_i64().expect("the boundary's time");
    let cases: [Case; 1] = [("a weekend gap's close-outs at another time", &|value| {
        value["program"]["work"][2]["closeouts"]["site"]["weekend"]["at"] = (at + 1).into()
    })];
    refused(&mut engine, &input, &taken, &cases);
    let (mut engine, input, taken) = mid_walk(&log, "rollover");
    let cases: [Case; 1] = [("a nested rollover at another time than its boundary's", &|value| {
        value["program"]["work"][2]["rollover"]["at"] = (at + 1).into()
    })];
    refused(&mut engine, &input, &taken, &cases);
}

/// A split that scales a later holder's trailing stop's record price out of range keeps that entry until it has
/// scaled the holder, so a unit between, on an engine whose derived indexes were rebuilt from its state, still finds
/// every stop's entry; and it takes the stop with the entry, as whole.
#[test]
fn a_split_losing_a_later_holder_s_record_price_resumes_on_a_rebuilt_engine() {
    let mut h = genesis(ProtocolVersion::LATEST);
    let mut clients = [numbered(20_000), numbered(20_001)];
    clients.sort_by_key(|client| client.account);
    clients.iter().for_each(|client| onboard(&mut h, client));
    let [first, trailing_holder] = &clients;
    // At a price a ninth of the input bound's third, scaling by 4/3 leaves the record price past the bound.
    h.price(AAPL, "900000000");
    let events = trade(&mut h, first, AAPL, Side::Buy, "0.00000002", "900000000");
    assert!(events.iter().any(|event| matches!(event, Event::Fill(_))), "{events:?}");
    let events =
        open_with(&mut h, trailing_holder, AAPL, Side::Buy, "0.00000002", "900000000", trailing(None, Some(500)));
    assert!(events.iter().any(|event| matches!(event, Event::Fill(_))), "{events:?}");
    schedule(&mut h, split("lost", 3, 4, next_friday_close(), next_ex_open()));
    h.advance_to(next_friday_close());
    both_ways(&mut h, Command::Tick);
    h.advance_to(next_ex_open());
    let (events, units) = both_ways(&mut h, Command::Tick);
    let removed = events.iter().find_map(|event| match event {
        Event::PositionLevelsRemoved { account, trail_bps, .. } => Some((*account, *trail_bps)),
        _ => None,
    });
    assert_eq!(removed, Some((trailing_holder.account, Some(500))), "{events:?}");
    assert!(h.engine.markets()[&AAPL].trail_peaks.is_empty(), "the entry went with its stop");
    assert!(units.units > 4, "{} units", units.units);
}

/// A split over trailing stops decides each stop as whole and unit by unit: a long's stop whose record price the
/// split scales out of range goes with it, though a later record price is kept; two stops sharing a kept record price
/// keep it, scaled, after the earlier holder's position rounds away and releases its stop; and the record price goes
/// only once no stop is left on it.
#[test]
fn a_split_over_shared_and_lost_record_prices_decides_each_trail_as_whole() {
    let mut h = genesis(ProtocolVersion::LATEST);
    let mut clients = [numbered(30_000), numbered(30_001), numbered(30_002)];
    clients.sort_by_key(|client| client.account);
    clients.iter().for_each(|client| onboard(&mut h, client));
    let [rounded, kept, lost] = &clients;
    let trail = || trailing(None, Some(500));
    // The lost stop's record price, 900m, scales by 4/3 past the input bound; the shared one, 600m, to 800m. The
    // lost stop trails by half, so the fall to 600m does not reach it.
    h.price(AAPL, "900000000");
    let filled = |events: Vec<Event>| assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");
    filled(open_with(&mut h, lost, AAPL, Side::Buy, "0.00000002", "900000000", trailing(None, Some(5_000))));
    h.price(AAPL, "600000000");
    filled(open_with(&mut h, rounded, AAPL, Side::Buy, "0.00000002", "600000000", trail()));
    filled(open_with(&mut h, kept, AAPL, Side::Buy, "0.00000002", "600000000", trail()));
    // One raw unit is left, which three for four rounds to nothing.
    filled(reduce(&mut h, rounded, AAPL, Side::Sell, "0.000000019", "600000000"));
    let peaks = &h.engine.markets()[&AAPL].trail_peaks;
    assert_eq!((peaks.held(), peaks.side(true).len()), (3, 2), "{peaks:?}");
    schedule(&mut h, split("trails", 3, 4, next_friday_close(), next_ex_open()));
    h.advance_to(next_friday_close());
    both_ways(&mut h, Command::Tick);
    h.advance_to(next_ex_open());
    let (events, _) = both_ways(&mut h, Command::Tick);
    let removed: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            Event::PositionLevelsRemoved { account, trail_bps, .. } => Some((*account, *trail_bps)),
            _ => None,
        })
        .collect();
    let mut wanted = vec![(rounded.account, Some(500)), (lost.account, Some(5_000))];
    wanted.sort();
    assert_eq!(removed, wanted, "{events:?}");
    let accounts = h.engine.accounts();
    assert!(accounts[&kept.account].levels[&AAPL].trail.is_some(), "the shared stop is kept");
    assert!(accounts[&rounded.account].positions.is_empty() && !accounts[&lost.account].positions.is_empty());
    let peaks = &h.engine.markets()[&AAPL].trail_peaks;
    let prices: Vec<_> = peaks.side(true).values().map(|peak| (peak.price, peak.stops)).collect();
    assert_eq!((peaks.held(), prices), (1, vec![(f("800000000"), 1)]), "{peaks:?}");
}

// ── Helpers ──

/// `corporate_book`'s log with ticks at `ticks` last.
fn corporate_log(n: u32, ticks: [Millis; 4]) -> Vec<engine_core::command::Sequenced> {
    let mut h = corporate_book(n);
    for at in ticks {
        h.advance_to(at);
        h.cmd(Command::Tick);
    }
    h.log
}

/// `n` holders of AAPL beside a client resting a buy on it with no position, a dividend at the first week's close
/// and open, and a two-for-one split at the next's: each of the four ticks applied whole and unit by unit.
fn corporate(n: u32) -> [Stepped; 4] {
    let mut h = corporate_book(n);
    [friday_close(), ex_open(), next_friday_close(), next_ex_open()].map(|at| {
        h.advance_to(at);
        let (events, units) = both_ways(&mut h, Command::Tick);
        assert!(!events.iter().any(|event| matches!(event, Event::CorporateActionFailed { .. })), "{events:?}");
        units
    })
}

/// `n` holders of AAPL beside a client resting a buy on it with no position, a dividend scheduled at the first week's
/// close and open, and a two-for-one split at the next's.
fn corporate_book(n: u32) -> Harness {
    let mut h = genesis(ProtocolVersion::LATEST);
    holders(&mut h, n);
    let resting = numbered(10_000);
    onboard(&mut h, &resting);
    let placed = rest(&mut h, &resting, AAPL, Side::Buy, "1", OrderKind::Limit { price: f("150") });
    assert!(placed.iter().any(|event| matches!(event, Event::OrderAccepted { .. })), "{placed:?}");
    schedule(&mut h, dividend("cash", friday_close(), ex_open()));
    schedule(&mut h, split("two-for-one", 2, 1, next_friday_close(), next_ex_open()));
    // A dividend still pending at the split's open.
    schedule(&mut h, dividend("later", ny(2026, 11, 6, 16, 0), ny(2026, 11, 9, 9, 30)));
    h
}

/// `n` clients long 10,000 oil each on 10,000 of cash, below its weekend margin, beside one that meets it, then the
/// first command after the gap starts: its units, and how many it closed out.
fn weekend(n: u8) -> (Stepped, usize) {
    let log = weekend_log(n);
    let closed = replayed(&log[..log.len() - 1]).apply(log.last().expect("the tick")).expect("in sequence");
    let closed = closed.iter().filter(|event| matches!(event, Event::CloseOut { .. })).count();
    (replay_both_ways(&log).pop().expect("the tick"), closed)
}

/// `weekend`'s log, the tick after the gap starts last.
fn weekend_log(n: u8) -> Vec<engine_core::command::Sequenced> {
    let mut h = weekend_book();
    let strong = client(&mut h, 1, "60000");
    trade(&mut h, &strong, OIL, Side::Buy, "10000", "70");
    for seed in 10..10 + n {
        let weak = client(&mut h, seed, "10000");
        trade(&mut h, &weak, OIL, Side::Buy, "10000", "70");
    }
    let close = chicago(2026, 10, 23, 16, 0);
    h.advance_to(close - 500);
    h.price(OIL, "70.5");
    h.advance_to(close + 20 * HOUR_MS);
    h.cmd(Command::Tick);
    h.log
}

/// `n` clients each holding oil and AAPL, then a tick an hour after the next rollover, which the timeline catches up:
/// its units.
fn rollover(n: u8) -> Stepped {
    let mut h = weekend_book();
    h.price(AAPL, "200");
    for seed in 10..10 + n {
        let holder = client(&mut h, seed, "100000");
        trade(&mut h, &holder, OIL, Side::Buy, "10", "70");
        trade(&mut h, &holder, AAPL, Side::Sell, "1", "200");
    }
    let at = h.engine.next_rollover().expect("a rollover is scheduled");
    h.advance_to(at + HOUR_MS);
    let events = h.cmd(Command::Tick);
    let applied = events.iter().find_map(|event| match event {
        Event::FinancingApplied { accounts, .. } => Some(*accounts),
        _ => None,
    });
    assert_eq!(applied, Some(u64::from(n)), "{events:?}");
    replay_both_ways(&h.log).pop().expect("the tick")
}

/// The latest version's log with oil on Globex hours carrying its weekend margin, priced at 70.
fn weekend_book() -> Harness {
    let mut h = genesis_with(ProtocolVersion::LATEST, globex(vec![]), OIL_WEEKEND_BPS, 0, v54_params());
    h.price(OIL, "70");
    h
}
