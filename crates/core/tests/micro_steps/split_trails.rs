//! Splits over trailing stops as micro-steps: each stop decided as whole, a later holder's lost record price never
//! leaving a unit an engine cannot rebuild its indexes in, and a split resumed with a crafted lost list or cursor
//! stepping to its halt.

use engine_core::Engine;
use engine_core::command::{Command, Sequenced};
use engine_core::event::Event;
use engine_core::machine::{CommandInput, Continuation};
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;

use crate::common::close_spread::{reduce, trade};
use crate::common::levels::{open_with, trailing};
use crate::common::micro::replayed;
use crate::common::{AAPL, Client, Harness, f};
use crate::snapshots::{both_ways, genesis, next_ex_open, next_friday_close, numbered, onboard, schedule, split};
use crate::tampered::Case;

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
    let (mut h, [rounded, kept, lost]) = trails_book();
    let (rounded, kept, lost) = (&rounded, &kept, &lost);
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

/// A split's scaling resumed with a lost list naming a record price a kept stop still follows, or with its cursor past
/// every account, steps to its halt without a panic, each unit on an engine whose derived indexes were rebuilt: the
/// list only decides which stops go, and the index passes over a stop whose entry is gone.
#[test]
fn a_split_resumed_with_another_lost_list_or_cursor_steps_to_its_halt() {
    let (mut h, _) = trails_book();
    h.advance_to(next_friday_close());
    h.cmd(Command::Tick);
    h.advance_to(next_ex_open());
    h.cmd(Command::Tick);
    let scaling = |top: &serde_json::Value| top["split"]["stage"]["scale"]["lost"].is_array();
    let (engine, _, taken) = walk_until(&h.log, scaling);
    let kept: Vec<u64> = engine.markets()[&AAPL].trail_peaks.side(true).keys().copied().collect();
    let top = taken["program"]["work"].as_array().expect("work").len() - 1;
    let cases: [Case; 2] = [
        ("a lost list naming a kept record price", &|value| {
            let lost = &mut value["program"]["work"][top]["split"]["stage"]["scale"]["lost"];
            lost.as_array_mut().expect("a list").push(serde_json::json!([true, kept[0]]));
        }),
        ("a cursor past every account", &|value| {
            value["program"]["work"][top]["split"]["stage"]["scale"]["after"] = format!("0x{}", "ff".repeat(20)).into()
        }),
    ];
    for (case, edit) in cases {
        let (mut engine, input, taken) = walk_until(&h.log, scaling);
        let mut value = taken.clone();
        edit(&mut value);
        let mut continuation = Continuation::decode(&serde_json::to_vec(&value).unwrap()).expect("it decodes");
        while continuation.halted().is_none() {
            engine.rebuild_transients();
            continuation = engine.step(continuation, &input).unwrap_or_else(|e| panic!("{case}: {e}")).0;
        }
    }
}

// ── Helpers ──

/// Three holders of AAPL with trailing stops, in account order, and a three-for-four split of it scheduled at the next
/// week's close and open: a holder whose position rounds away, sharing its stop's record price with the second, kept,
/// and a third whose record price the split scales past the input bound.
fn trails_book() -> (Harness, [Client; 3]) {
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
    (h, clients)
}

/// The engine, the input and the continuation's encoding at the first unit boundary of the last command of `log`
/// whose walk on top `top` picks.
fn walk_until(
    log: &[Sequenced],
    top: impl Fn(&serde_json::Value) -> bool,
) -> (Engine, CommandInput, serde_json::Value) {
    let (last, before) = log.split_last().expect("commands");
    let mut engine = replayed(before);
    let input = CommandInput::new(last.clone(), None);
    let mut continuation = Continuation::init(last.seq, last.ts, input.commitment(), true);
    loop {
        continuation = engine.step(continuation, &input).expect("a unit").0;
        let value: serde_json::Value = serde_json::from_slice(&continuation.encode()).expect("an encoding");
        if value["program"]["work"].as_array().and_then(|work| work.last()).is_some_and(&top) {
            return (engine, input, value);
        }
        assert!(continuation.halted().is_none(), "the command has no such walk");
    }
}
