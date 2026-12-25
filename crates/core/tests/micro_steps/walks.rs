//! A price's consequences, fills and multi-orders as micro-steps: each walk takes one member a unit, so a unit's
//! reads do not grow with the members, and every case replays whole and unit by unit to the same events, roots and
//! entry digests.

use engine_core::command::{AdminCommand, Command, OrderKind, Sequenced};
use engine_core::event::Event;
use engine_core::machine::{CommandInput, Continuation, Phase, StepError};
use engine_core::protocol::ProtocolVersion;
use engine_core::toxicity::HORIZON_MS;
use engine_core::types::{MarketId, Side};
use engine_core::{CloseoutOracle, Engine};

use crate::common::batch::{legs, multi_order};
use crate::common::levels::{levels, open_with, order_with, trailing};
use crate::common::micro::{
    Stepped, copy, largest_by_collection, replay_both_ways, replay_both_ways_rebuilding, replayed,
};
use crate::common::portfolio::{pairs, params_with};
use crate::common::toxicity::v54_params;
use crate::common::weekend::{client, genesis_listing, genesis_with, globex};
use crate::common::witness::prove_log;
use crate::common::{BTC, Client, ETH, Harness, f};
use crate::tampered::Case;

#[test]
fn a_crash_closes_out_one_position_a_unit_whatever_the_holders() {
    let (small, small_closed) = crash(3);
    let (large, large_closed) = crash(12);
    assert_eq!((small_closed, large_closed), (3, 12));
    // Each close-out is a unit of its own, and no unit reads more with more holders.
    assert!(units_in(&small, Phase::Prices) >= 3 && units_in(&large, Phase::Prices) >= 12);
    assert_eq!(
        small.largest_read,
        large.largest_read,
        "a unit's reads grow with the holders: {} against {}",
        largest_by_collection(&small),
        largest_by_collection(&large)
    );
}

#[test]
fn a_level_round_takes_one_candidate_a_unit_and_fires_one_a_unit() {
    let (small, small_fired) = stops(3);
    let (large, large_fired) = stops(12);
    assert_eq!((small_fired, large_fired), (3, 12));
    // A candidate taken and a candidate fired are each a unit.
    assert!(units_in(&large, Phase::Prices) >= 2 * 12, "{} units", units_in(&large, Phase::Prices));
    assert_eq!(
        small.largest_read,
        large.largest_read,
        "a unit's reads grow with the candidates: {} against {}",
        largest_by_collection(&small),
        largest_by_collection(&large)
    );
}

/// A raised stress floor moves the market's inputs, so the next price's round keys every level in the market again;
/// on an engine that keeps its indexes between units that upkeep is the index's own, and no unit reads more for it.
#[test]
fn the_level_index_upkeep_a_stress_change_sets_off_reads_nothing_of_the_units() {
    let few = stops_after_a_floor(3);
    let many = stops_after_a_floor(12);
    assert_eq!(
        few.largest_read,
        many.largest_read,
        "a unit's reads grow with the levels keyed again: {} against {}",
        largest_by_collection(&few),
        largest_by_collection(&many)
    );
}

/// A multi-order's leg that closes a position built from many fills matches one markout a unit, reading no more the
/// more its overlay holds.
#[test]
fn a_multi_order_leg_matching_many_fills_reads_no_more_for_them() {
    let few = multi_matching(10);
    let many = multi_matching(100);
    assert!(many.units > 100, "{} units", many.units);
    assert_eq!(
        few.largest_read,
        many.largest_read,
        "a unit's reads grow with the markouts the leg matched: {} against {}",
        largest_by_collection(&few),
        largest_by_collection(&many)
    );
}

#[test]
fn the_resting_orders_a_price_reaches_fill_one_a_unit() {
    let (small, small_filled) = limits(3);
    let (large, large_filled) = limits(12);
    assert_eq!((small_filled, large_filled), (3, 12));
    assert!(units_in(&large, Phase::Prices) >= 12);
    assert_eq!(
        small.largest_read,
        large.largest_read,
        "a unit's reads grow with the orders: {} against {}",
        largest_by_collection(&small),
        largest_by_collection(&large)
    );
}

#[test]
fn a_fill_matching_1000_tiny_opposite_legs_takes_one_markout_a_unit() {
    let few = tiny_legs(10);
    let many = tiny_legs(1_000);
    assert!(units_in(&many, Phase::Dispatch) > 1_000, "{} units", units_in(&many, Phase::Dispatch));
    assert_eq!(
        few.largest_read,
        many.largest_read,
        "a unit's reads grow with the legs matched: {} against {}",
        largest_by_collection(&few),
        largest_by_collection(&many)
    );
}

#[test]
fn a_refused_multi_order_leaves_the_state_as_it_was_between_its_units() {
    let (mut h, a, markets) = ten_markets();
    let specs = |quoted_last: &str| {
        let mut specs: Vec<(MarketId, Side, &str, &str)> =
            markets.iter().map(|market| (*market, Side::Buy, "0.01", "100")).collect();
        specs[9].3 = quoted_last;
        legs(&specs)
    };
    let nonce = h.engine.next_request_nonce(a.account);
    let refused = h.cmd(multi_order(&h, &a, a.account, nonce, specs("1"), false, None));
    assert!(matches!(refused[..], [Event::MultiOrderRejected { leg: Some(9), .. }]), "{refused:?}");
    let roots = dispatch_roots(&h.log);
    assert!(roots.len() >= 10, "one leg a unit: {} units", roots.len());
    assert!(roots.windows(2).all(|pair| pair[0] == pair[1]), "a refused order's legs never reach the state");
    let nonce = h.engine.next_request_nonce(a.account);
    let accepted = h.cmd(multi_order(&h, &a, a.account, nonce, specs("100"), false, None));
    assert!(matches!(accepted.first(), Some(Event::MultiOrderAccepted { .. })), "{accepted:?}");
    let roots = dispatch_roots(&h.log);
    // The legs' units leave the state as it was; the overlay's parts then reach it one a unit.
    let moved = roots.windows(2).filter(|pair| pair[0] != pair[1]).count();
    assert!(moved >= 2 && roots[..10].windows(2).all(|pair| pair[0] == pair[1]), "{moved} units moved the root");
    replay_both_ways(&h.log);
}

#[test]
fn no_unit_of_a_refused_multi_order_reads_more_with_more_markouts_queued() {
    let quiet = refused_multi(0);
    let busy = refused_multi(100);
    assert!(quiet.units >= 10, "one leg a unit: {} units", quiet.units);
    assert_eq!(
        quiet.largest_read,
        busy.largest_read,
        "a unit's reads grow with the markouts queued: {} against {}",
        largest_by_collection(&quiet),
        largest_by_collection(&busy)
    );
}

#[test]
fn every_unit_of_a_dispatch_or_price_walk_resumes_from_its_encoding_on_a_rebuilt_engine() {
    // Each case's log replays both ways; the cases above ran their counts on the same replay.
    let (mut h, a) = latest();
    let b = client(&mut h, 2, "100000");
    let stop = levels(None, Some("99000"));
    open_with(&mut h, &a, BTC, Side::Buy, "0.1", "100000", stop);
    let limit = OrderKind::Limit { price: f("98000") };
    order_with(&mut h, &b, BTC, Side::Buy, "0.1", limit, false, levels(Some("120000"), None));
    h.price(BTC, "97500");
    let stepped = replay_both_ways(&h.log);
    assert!(stepped.last().is_some_and(|price| units_in(price, Phase::Prices) >= 3));
}

/// Under the close-out oracle each level round's candidates are checked against every level and trail in their
/// market, and each resting-order walk's triggered orders against every order resting there, and a test cannot pass
/// without reaching each.
#[test]
fn the_oracle_checks_level_rounds_trails_and_triggers_against_full_scans() {
    let (mut h, a) = latest();
    let b = client(&mut h, 2, "100000");
    let c = client(&mut h, 3, "100000");
    open_with(&mut h, &a, BTC, Side::Buy, "0.1", "100000", levels(None, Some("99000")));
    open_with(&mut h, &b, BTC, Side::Buy, "0.1", "100000", trailing(None, Some(100)));
    let limit = OrderKind::Limit { price: f("98000") };
    order_with(&mut h, &c, BTC, Side::Buy, "0.1", limit, false, levels(None, None));
    h.price(BTC, "97500");
    let mut engine = Engine::new();
    engine.set_closeout_oracle(CloseoutOracle { verify: true, ..CloseoutOracle::default() });
    h.log.iter().for_each(|sequenced| drop(engine.apply(sequenced).expect("in sequence")));
    let coverage = engine.closeout_coverage();
    assert!(coverage.level_rounds > 0 && coverage.levels_reached > 0, "{coverage:?}");
    assert!(coverage.trails_reached > 0, "{coverage:?}");
    assert!(coverage.trigger_walks > 0 && coverage.orders_triggered > 0, "{coverage:?}");
}

/// Each tampered continuation is refused before it changes anything, and the one it was taken from resumes.
#[test]
fn a_continuation_naming_walks_no_unit_resumes_from_is_refused() {
    let (mut h, _) = latest();
    for seed in 10..13 {
        let holder = client(&mut h, seed, "100000");
        open_with(&mut h, &holder, BTC, Side::Buy, "0.1", "100000", levels(None, Some("99000")));
    }
    h.price(BTC, "98500");
    let (mut engine, input, taken) = mid_walk(&h.log, "level_round");
    let round = |value: &mut serde_json::Value| value["program"]["work"][1]["level_round"].clone();
    assert!(round(&mut taken.clone())["round"].is_object(), "{taken}");
    let cases: [Case; 7] = [
        ("a walk in a phase that starts none", &|value| value["program"]["frames"][0]["phase"] = "rollovers".into()),
        ("a walk of a kind the phase does not start", &|value| {
            value["program"]["frames"][0]["phase"] = "markouts".into()
        }),
        ("a walk with no caller the phase starts", &|value| {
            let top = value["program"]["work"][1].clone();
            value["program"]["work"] = serde_json::json!([top]);
        }),
        ("a walk on top that waits for one it called", &|value| {
            value["program"]["work"][1]["level_round"]["round"]["firing"] = true.into()
        }),
        ("a walk on top no unit ends at", &|value| {
            let bottom = value["program"]["work"][0].clone();
            value["program"]["work"] = serde_json::json!([bottom]);
        }),
        ("a level round of a market not listed", &|value| {
            value["program"]["work"][1]["level_round"]["market"] = 99.into()
        }),
        ("a multi-order's events held with no multi-order", &|value| {
            value["stream"]["earlier"]["group"] = serde_json::json!([])
        }),
    ];
    let root = engine.state_root();
    for (case, edit) in cases {
        let mut value = taken.clone();
        edit(&mut value);
        let continuation = Continuation::decode(&serde_json::to_vec(&value).unwrap()).expect("it decodes");
        let refused = engine.step(continuation, &input).map(|(_, report)| report);
        assert_eq!(refused, Err(StepError::Malformed), "{case}");
        assert_eq!(engine.state_root(), root, "{case} changed nothing");
    }
    let continuation = Continuation::decode(&serde_json::to_vec(&taken).unwrap()).expect("it decodes");
    engine.step(continuation, &input).expect("the continuation as taken resumes");
}

// ── Helpers ──

/// The engine, the input and the continuation's encoding at the first unit boundary of the last command of `log`
/// whose walk on top is of `kind`.
pub(crate) fn mid_walk(log: &[Sequenced], kind: &str) -> (Engine, CommandInput, serde_json::Value) {
    let (last, before) = log.split_last().expect("commands");
    let mut engine = replayed(before);
    let input = CommandInput::new(last.clone(), None);
    let mut continuation = Continuation::init(last.seq, last.ts, input.commitment(), true);
    loop {
        continuation = engine.step(continuation, &input).expect("a unit").0;
        let value: serde_json::Value = serde_json::from_slice(&continuation.encode()).expect("an encoding");
        let top = value["program"]["work"].as_array().and_then(|work| work.last().cloned());
        if top.is_some_and(|top| top.get(kind).is_some()) {
            return (engine, input, value);
        }
        assert!(continuation.halted().is_none(), "the command has no {kind} walk");
    }
}

/// A markout that waits for its market's index goes behind the queue's back and back to the front, and its account's
/// count stays one: whole and unit by unit to the same root, which a rebuild's equals.
#[test]
fn a_markout_waiting_for_an_index_keeps_its_accounts_count() {
    let (mut h, a) = latest();
    open_with(&mut h, &a, BTC, Side::Buy, "0.1", "100000", levels(None, None));
    assert_eq!(h.engine.account_counts(a.account).markouts, 1);
    // At the horizon BTC's quotes are stale, so the pass attempts the markout and puts it back.
    h.advance(HORIZON_MS);
    h.cmd(Command::Tick);
    assert_eq!(h.engine.account_counts(a.account).markouts, 1, "the markout still waits, counted once");
    let root = h.engine.state_root();
    assert_eq!(copy(&h.engine).state_root(), root, "the incremental root differs from a rebuild's");
    let tick = replay_both_ways(&h.log).pop().expect("the tick");
    assert!(tick.units_in(Phase::Markouts) >= 2, "attempted and put back in units of their own");
    prove_log(&h.log, |_| {});
}

/// A sell closing three buys of an account whose position holds a stop loss, each buy within the horizon at the same
/// index: its booking matches one buy a unit, the position closed and its stop loss still set until the booking ends,
/// and every unit of the log proves from its witness, built from the unit's reads, to the whole engine's claim.
#[test]
fn the_units_of_a_close_matching_earlier_fills_prove_from_their_witnesses() {
    let (mut h, a) = latest();
    open_with(&mut h, &a, BTC, Side::Buy, "0.01", "100000", levels(None, Some("90000")));
    for _ in 0..2 {
        open_with(&mut h, &a, BTC, Side::Buy, "0.01", "100000", levels(None, None));
    }
    let events = open_with(&mut h, &a, BTC, Side::Sell, "0.03", "100000", levels(None, None));
    assert!(events.iter().any(|event| matches!(event, Event::PositionLevelsRemoved { .. })), "{events:?}");
    assert!(h.engine.accounts()[&a.account].positions.is_empty());
    replay_both_ways(&h.log);
    // Unit by unit, the booking yields after each matched buy, the position closed but kept with its stop loss.
    let (last, before) = h.log.split_last().expect("the close");
    let mut engine = replayed(before);
    let input = CommandInput::new(last.clone(), None);
    let mut continuation = Continuation::init(last.seq, last.ts, input.commitment(), true);
    let mut matching = 0;
    while continuation.halted().is_none() {
        continuation = engine.step(continuation, &input).expect("an honest unit").0;
        let value: serde_json::Value = serde_json::from_slice(&continuation.encode()).expect("an encoding");
        let booking = value["program"]["work"].as_array().and_then(|work| work.last()).map(|top| &top["book"]);
        if booking.is_some_and(|booking| booking["booked"].is_object()) {
            let acct = &engine.accounts()[&a.account];
            assert!(acct.positions[&BTC].qty.is_zero() && acct.levels.contains_key(&BTC), "{acct:?}");
            matching += 1;
        }
    }
    assert!(matching >= 3, "a unit a matched buy: {matching}");
    prove_log(&h.log, |_| {});
}

/// The latest version's book, BTC priced at 100000 and client 1 holding 2m.
pub(crate) fn latest() -> (Harness, Client) {
    let mut h = genesis_with(ProtocolVersion::LATEST, globex(vec![]), 750, 0, v54_params());
    h.price(BTC, "100000");
    let a = client(&mut h, 1, "2000000");
    (h, a)
}

/// `n` clients each holding 0.15 BTC on 2000 of cash, then a price a tenth down that closes each out: the price's
/// units, and how many it closed out.
fn crash(n: u8) -> (Stepped, usize) {
    let (mut h, _) = latest();
    for seed in 10..10 + n {
        let holder = client(&mut h, seed, "2000");
        let events = open_with(&mut h, &holder, BTC, Side::Buy, "0.15", "100000", levels(None, None));
        assert!(events.iter().any(|event| matches!(event, Event::Fill(_))), "{events:?}");
    }
    let events = h.price(BTC, "90000");
    let closed = events.iter().filter(|event| matches!(event, Event::CloseOut { .. })).count();
    (replay_both_ways(&h.log).pop().expect("the price"), closed)
}

/// `n` clients each long 0.1 BTC with a stop loss at 99000, then a price through it: the price's units, and how
/// many stops it fired.
fn stops(n: u8) -> (Stepped, usize) {
    let (mut h, _) = latest();
    for seed in 10..10 + n {
        let holder = client(&mut h, seed, "100000");
        open_with(&mut h, &holder, BTC, Side::Buy, "0.1", "100000", levels(None, Some("99000")));
    }
    let events = h.price(BTC, "98500");
    let fired = events.iter().filter(|event| matches!(event, Event::PositionLevelTriggered { .. })).count();
    (replay_both_ways(&h.log).pop().expect("the price"), fired)
}

/// `stops`, BTC's stress floor raised to level 1 before the price: the price's units on an engine that keeps its
/// indexes between them.
fn stops_after_a_floor(n: u8) -> Stepped {
    let (mut h, _) = latest();
    for seed in 10..10 + n {
        let holder = client(&mut h, seed, "100000");
        open_with(&mut h, &holder, BTC, Side::Buy, "0.1", "100000", levels(None, Some("99000")));
    }
    h.operate(AdminCommand::SetStressFloor { market: Some(BTC), level: 1 });
    let events = h.price(BTC, "98500");
    assert!(events.iter().any(|event| matches!(event, Event::PositionLevelTriggered { .. })), "{events:?}");
    replay_both_ways_rebuilding(&h.log, false).pop().expect("the price")
}

/// `n` buys of 0.01 BTC at 100, then a multi-order selling the 0.01 times `n` they hold beside a buy of ETH: the
/// order's units.
fn multi_matching(n: usize) -> Stepped {
    let (mut h, a, _) = ten_markets();
    for _ in 0..n {
        open_with(&mut h, &a, BTC, Side::Buy, "0.01", "100", levels(None, None));
    }
    let qty = f("0.01").mul_int(n as i64).to_string();
    let specs = [(BTC, Side::Sell, qty.as_str(), "100"), (ETH, Side::Buy, "0.01", "100")];
    let nonce = h.engine.next_request_nonce(a.account);
    let accepted = h.cmd(multi_order(&h, &a, a.account, nonce, legs(&specs), false, None));
    assert!(matches!(accepted.first(), Some(Event::MultiOrderAccepted { .. })), "{accepted:?}");
    replay_both_ways(&h.log).pop().expect("the order")
}

/// `n` clients each resting a buy of 0.1 BTC at 99000, then a price that reaches them: the price's units, and how
/// many orders it filled.
fn limits(n: u8) -> (Stepped, usize) {
    let (mut h, _) = latest();
    for seed in 10..10 + n {
        let holder = client(&mut h, seed, "100000");
        let limit = OrderKind::Limit { price: f("99000") };
        order_with(&mut h, &holder, BTC, Side::Buy, "0.1", limit, false, levels(None, None));
    }
    let events = h.price(BTC, "98900");
    let filled = events.iter().filter(|event| matches!(event, Event::Fill(_))).count();
    (replay_both_ways(&h.log).pop().expect("the price"), filled)
}

/// A ten-leg multi-order whose last leg slips, refused, after `fills` fills of another client in BTC queued their
/// markouts: the order's units.
fn refused_multi(fills: usize) -> Stepped {
    let (mut h, a, markets) = ten_markets();
    let b = client(&mut h, 2, "1000000");
    for _ in 0..fills {
        open_with(&mut h, &b, BTC, Side::Buy, "0.01", "100", levels(None, None));
    }
    let mut specs: Vec<(MarketId, Side, &str, &str)> =
        markets.iter().map(|market| (*market, Side::Buy, "0.01", "100")).collect();
    specs[9].3 = "1";
    let nonce = h.engine.next_request_nonce(a.account);
    let refused = h.cmd(multi_order(&h, &a, a.account, nonce, legs(&specs), false, None));
    assert!(matches!(refused[..], [Event::MultiOrderRejected { leg: Some(9), .. }]), "{refused:?}");
    replay_both_ways(&h.log).pop().expect("the order")
}

/// `n` buys of 0.01 BTC at one stamp, then one sell that closes them all, matching each buy's markout: the sell's
/// units.
fn tiny_legs(n: usize) -> Stepped {
    let (mut h, a) = latest();
    let buy = OrderKind::Market { quoted: f("100000"), max_slippage_bps: None };
    for _ in 0..n {
        let events = order_with(&mut h, &a, BTC, Side::Buy, "0.01", buy, false, levels(None, None));
        assert!(events.iter().any(|event| matches!(event, Event::Fill(_))), "{events:?}");
    }
    let qty = f("0.01").mul_int(n as i64).to_string();
    let events = open_with(&mut h, &a, BTC, Side::Sell, &qty, "100000", levels(None, None));
    assert!(events.iter().any(|event| matches!(event, Event::Fill(fill) if fill.position.is_zero())), "{events:?}");
    replay_both_ways(&h.log).pop().expect("the closing sell")
}

/// The units `stepped` ran in `phase`, drains left out.
fn units_in(stepped: &Stepped, phase: Phase) -> usize {
    stepped.phases.iter().filter(|at| **at == phase).count()
}

/// The state root after each unit of the last command of `log` that runs in its dispatch phase.
fn dispatch_roots(log: &[Sequenced]) -> Vec<[u8; 32]> {
    let (last, before) = log.split_last().expect("commands");
    let mut engine: Engine = replayed(before);
    let input = CommandInput::new(last.clone(), None);
    let mut continuation = Continuation::init(last.seq, last.ts, input.commitment(), true);
    let mut roots = Vec::new();
    while continuation.halted().is_none() {
        let report;
        (continuation, report) = engine.step(continuation, &input).expect("a unit");
        if report.phase == Phase::Dispatch && !report.drain {
            roots.push(engine.state_root());
        }
    }
    roots
}

/// The latest version's book with ten crypto markets listed and priced at 100, client 1 funded.
pub(crate) fn ten_markets() -> (Harness, Client, Vec<MarketId>) {
    let listed: Vec<MarketId> = (11..19).collect();
    let genesis = genesis_listing(ProtocolVersion::LATEST, globex(vec![]), (750, 0), params_with(pairs(100)), &listed);
    let mut h = genesis;
    let a = client(&mut h, 1, "1000000");
    let markets: Vec<MarketId> = [BTC, ETH].into_iter().chain(listed).collect();
    markets.iter().for_each(|market| drop(h.price(*market, "100")));
    (h, a, markets)
}
