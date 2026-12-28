//! Commands as micro-steps (`Engine::step`), each replayed whole and unit by unit to the same events, roots and entry
//! digests: an event longer than a unit's 64 KiB streams across units with the string it copies from the command
//! kept as its place in the input, a refused and an accepted ten-leg multi-order rewrite only their own group, the
//! emission close takes one account a unit, a step from HALT is the identity, and claims agree when computed twice.

#[path = "micro_steps/admin.rs"]
mod admin;
mod common;
#[path = "micro_steps/corporate.rs"]
mod corporate;
#[path = "micro_steps/mass.rs"]
mod mass;
#[path = "withdrawals/setup.rs"]
mod setup;
#[allow(dead_code)]
#[path = "corporate_snapshots/support.rs"]
mod snapshots;
#[path = "micro_steps/split_trails.rs"]
mod split_trails;
#[path = "micro_steps/tampered.rs"]
mod tampered;
#[path = "micro_steps/timeline_mass.rs"]
mod timeline_mass;
#[path = "micro_steps/walks.rs"]
mod walks;

use std::fs;
use std::path::Path;

use common::batch::{legs, multi_order};
use common::emissions::{funded, next_period, round_trip};
use common::micro::{Stepped, replay_both_ways, replayed, step_through};
use common::notes::{governed, holder, redeem, set_terms, subscribe, terms};
use common::portfolio::{genesis_with_grid, pairs, params_with};
use common::weekend::{client, genesis_listing, globex};
use common::{BTC, ETH, Harness, acct, f};
use engine_core::command::{Command, Sequenced};
use engine_core::emissions::weight_leaf;
use engine_core::event::Event;
use engine_core::machine::{CommandInput, Continuation, EVENT_BYTES_PER_UNIT, Phase, ReadMode, StepError, UnitReads};
use engine_core::price::SourceQuote;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{MarketId, Side};
use engine_core::withdrawal::MAX_WITHDRAWAL_APPROVALS_PER_COMMAND;

#[test]
fn a_malformed_quote_naming_a_200_kib_source_streams_from_the_input_both_ways() {
    // Before `V114`, whose cap refuses a source's name past 32 bytes naming none of it, the refusal names the source.
    let mut h = genesis_with_grid(ProtocolVersion::V113, pairs(100), 750, 0);
    h.price(BTC, "100000");
    let source: String = (0..200 * 1024).map(|i| char::from(b'a' + (i * 7 % 26) as u8)).collect();
    let quote = SourceQuote { source: source.clone(), mid: f("100000"), ts: -1, contract: None };
    let events = h.cmd(Command::Prices { market: BTC, quotes: vec![quote] });
    let reason = format!("malformed quote from {source}");
    assert!(events.contains(&Event::PricesRejected { market: BTC, reason }), "{events:?}");
    let stepped = replay_both_ways(&h.log);
    let last = stepped.last().expect("the price command");
    // The event's 200 KiB stream 64 KiB a unit, and between units the continuation keeps the source as its place in
    // the input, not as bytes.
    assert!(last.drains >= (200 * 1024 / EVENT_BYTES_PER_UNIT) as u64 - 1, "{} drain units", last.drains);
    assert!(last.largest_continuation < 4_096, "a continuation of {} bytes", last.largest_continuation);
}

#[test]
fn a_refused_and_an_accepted_ten_leg_multi_order_replay_both_ways() {
    let (mut h, a, markets) = ten_markets();
    let specs = |quoted_last: &str| {
        let mut specs: Vec<(MarketId, Side, &str, &str)> =
            markets.iter().map(|market| (*market, Side::Buy, "0.01", "100")).collect();
        specs[9].3 = quoted_last;
        legs(&specs)
    };
    // The tenth leg's quote is far from its price: nine legs fill and are rolled back with their events.
    let nonce = h.engine.next_request_nonce(a.account);
    let refused = h.cmd(multi_order(&h, &a, a.account, nonce, specs("1"), false, None));
    assert!(matches!(refused[..], [Event::MultiOrderRejected { leg: Some(9), .. }]), "{refused:?}");
    let nonce = h.engine.next_request_nonce(a.account);
    let accepted = h.cmd(multi_order(&h, &a, a.account, nonce, specs("100"), false, None));
    assert!(
        matches!(accepted.first(), Some(Event::MultiOrderAccepted { legs, .. }) if legs.len() == 10),
        "{accepted:?}"
    );
    replay_both_ways(&h.log);
}

#[test]
fn the_emission_close_weighs_and_allocates_one_account_a_unit() {
    let mut h = Harness::emitting(1_000_000);
    let accounts: [_; 5] = funded(&mut h);
    let trades: Vec<_> = accounts.iter().map(|account| (*account, "1")).collect();
    round_trip(&mut h, &trades, "100000", "99900");
    let events = next_period(&mut h);
    assert_eq!(events.iter().filter(|event| matches!(event, Event::EmissionAllocated { .. })).count(), 5);
    let stepped = replay_both_ways(&h.log);
    let close = stepped.last().expect("the tick that closes the period");
    let units_in = |phase: Phase| close.phases.iter().filter(|at| **at == phase).count();
    assert_eq!((units_in(Phase::EmissionWeigh), units_in(Phase::EmissionAllocate)), (5, 5));
}

#[test]
fn the_stress_refresh_takes_one_market_a_unit() {
    let mut h = Harness::emitting(1_000_000);
    h.price(BTC, "100000");
    let markets = h.engine.markets().len();
    let stepped = replay_both_ways(&h.log);
    let last = stepped.last().expect("the price");
    assert_eq!(last.phases.iter().filter(|phase| **phase == Phase::StressMarkets).count(), markets);
}

#[test]
fn withdrawal_approvals_take_one_a_unit_up_to_the_bound() {
    let mut h = setup::v22();
    let a = common::acct(1);
    setup::deposit(&mut h, a, "10");
    setup::win(&mut h, a);
    setup::withdraw(&mut h, a, "20");
    for _ in 0..20 {
        setup::withdraw(&mut h, a, "1");
    }
    let bounded = setup::capital(&mut h, "21");
    assert_eq!(setup::approvals(&bounded).len(), MAX_WITHDRAWAL_APPROVALS_PER_COMMAND);
    let rest = setup::approvals(&setup::capital(&mut h, "100")).len();
    assert!(rest > 0 && rest < MAX_WITHDRAWAL_APPROVALS_PER_COMMAND);
    let stepped = replay_both_ways(&h.log);
    let units = |stepped: &Stepped| stepped.phases.iter().filter(|phase| **phase == Phase::Withdrawals).count();
    // The bound ends the walk at its last approval; a shorter walk ends at the unit whose head waits.
    assert_eq!(units(&stepped[stepped.len() - 2]), MAX_WITHDRAWAL_APPROVALS_PER_COMMAND);
    assert_eq!(units(&stepped[stepped.len() - 1]), rest + 1);
}

#[test]
fn note_payments_take_one_redemption_a_unit() {
    let mut h = governed(ProtocolVersion::V95, "90000000");
    set_terms(&mut h, 1, terms(30_000));
    for seed in 0x80..0x83 {
        let lp = holder(&mut h, seed, "10");
        subscribe(&mut h, &lp, "10");
        redeem(&mut h, &lp, "10");
    }
    h.advance(28 * 86_400_000);
    let paid = h.cmd(Command::Tick).iter().filter(|event| matches!(event, Event::NotesRedeemed(_))).count();
    assert_eq!(paid, 3);
    let stepped = replay_both_ways(&h.log);
    let tick = stepped.last().expect("the tick");
    assert_eq!(tick.phases.iter().filter(|phase| **phase == Phase::NotePayments).count(), paid + 1);
}

#[test]
fn a_step_with_another_commands_input_or_out_of_sequence_is_refused() {
    let mut h = Harness::emitting(1_000_000);
    h.price(BTC, "100000");
    let (last, before) = h.log.split_last().expect("commands");
    let mut engine = replayed(before);
    let input = CommandInput::new(last.clone(), None);
    let other = CommandInput::new(Sequenced { cmd: Command::Tick, ..last.clone() }, None);
    let init = Continuation::init(last.seq, last.ts, input.commitment(), true);
    assert_eq!(engine.step(init.clone(), &other).map(|(_, report)| report), Err(StepError::InputMismatch));
    // The engine one command behind: the command's first phase refuses its seq, and changes nothing.
    let mut behind = replayed(&before[..before.len() - 1]);
    let root = behind.state_root();
    let mut continuation = init;
    while continuation.frames()[0].phase == Phase::Input {
        continuation = behind.step(continuation, &input).expect("an input unit").0;
    }
    let refused = behind.step(continuation, &input).map(|(_, report)| report);
    assert!(matches!(refused, Err(StepError::Sequence(_))), "{refused:?}");
    assert_eq!(behind.state_root(), root, "a refused step changes nothing");
}

#[test]
fn a_step_from_halt_is_the_identity_and_every_other_step_moves() {
    let mut h = Harness::emitting(1_000_000);
    let [account] = funded(&mut h);
    round_trip(&mut h, &[(account, "1")], "100000", "99900");
    next_period(&mut h);
    let (last, before) = h.log.split_last().expect("commands");
    let mut engine = replayed(before);
    let input = CommandInput::new(last.clone(), None);
    let mut continuation = Continuation::init(last.seq, last.ts, input.commitment(), true);
    while continuation.halted().is_none() {
        let previous = continuation.hash();
        continuation = engine.step(continuation, &input).expect("a unit").0;
        assert_ne!(continuation.hash(), previous, "a step before HALT moves the continuation");
    }
    let (halted, root) = (continuation.clone(), engine.state_root());
    let (after, report) = engine.step(continuation, &input).expect("the identity");
    assert!(report.events.is_empty());
    assert_eq!((after, engine.state_root()), (halted, root), "a step from HALT is the identity");
}

#[test]
fn claims_inside_the_emission_close_agree_when_computed_twice() {
    let mut h = Harness::emitting(1_000_000);
    let accounts: [_; 3] = funded(&mut h);
    let trades: Vec<_> = accounts.iter().map(|account| (*account, "1")).collect();
    round_trip(&mut h, &trades, "100000", "99900");
    next_period(&mut h);
    let (last, before) = h.log.split_last().expect("commands");
    let input = CommandInput::new(last.clone(), None);
    let units = step_through(&mut replayed(before), last, None, true, false).units;
    let mut claims = Vec::new();
    for step in [0, 1, units / 2, units - 1, units, units + 7] {
        let (first, _) = replayed(before).claim_at(&input, true, step).expect("a claim");
        let (second, _) = replayed(before).claim_at(&input, true, step).expect("a claim");
        assert_eq!(first, second, "step {step}");
        claims.push(first);
    }
    assert_eq!(
        claims[0].root,
        alloy_primitives::B256::from(replayed(before).state_root()),
        "INIT's root is the parent's"
    );
    assert_eq!(claims[4], claims[5], "every step past HALT claims HALT");
    assert_ne!(claims[3], claims[4]);
}

#[test]
fn a_unit_records_its_reads_by_mode() {
    let mut h = Harness::emitting(1_000_000);
    let [account] = funded(&mut h);
    h.price(BTC, "100000");
    h.market_order(account, BTC, Side::Buy, "1", "100000");
    let (last, before) = h.log.split_last().expect("commands");
    let mut engine = replayed(before);
    let input = CommandInput::new(last.clone(), None);
    let mut continuation = Continuation::init(last.seq, last.ts, input.commitment(), true);
    let mut dispatch = None;
    while continuation.halted().is_none() {
        let report;
        (continuation, report) = engine.step(continuation, &input).expect("a unit");
        if report.phase == Phase::Dispatch {
            dispatch = Some(report.reads);
        }
    }
    let reads = dispatch.expect("the order's dispatch unit");
    let key = serde_json::to_string(&account).unwrap();
    assert!(reads.reads.iter().any(|read| read.collection == "accounts"
        && read.mode == ReadMode::Key
        && read.key.as_deref() == Some(key.as_str())));
    assert!(reads.reads.iter().any(|read| read.collection == "markets" && read.mode == ReadMode::Key));
    assert!(reads.entries() >= 2);
}

/// Each case is refused before it changes anything; the tick closes the open emission period, so the close's own
/// cases differ from one that steps in the field they name alone.
#[test]
fn a_continuation_naming_a_place_no_unit_resumes_from_is_refused() {
    let h = Harness::emitting(1_000_000);
    let mut engine = replayed(&h.log);
    let emissions = engine.emissions().expect("emissions are initialised");
    let (open, budget) = (emissions.period, emissions.schedule.budget(emissions.period));
    let tick = Sequenced { seq: h.log.len() as u64, ts: emissions.schedule.period_end(open), cmd: Command::Tick };
    let input = CommandInput::new(tick.clone(), None);
    let altered = |edit: &dyn Fn(&mut serde_json::Value)| {
        let mut value: serde_json::Value =
            serde_json::from_slice(&Continuation::init(tick.seq, tick.ts, input.commitment(), true).encode()).unwrap();
        edit(&mut value);
        Continuation::decode(&serde_json::to_vec(&value).unwrap()).expect("it decodes")
    };
    // The open period's close in `phase` at `budget`, closing to `current`, with `allocated` allocated and one
    // account's `weight` of `total`, which the allocation takes next.
    let closing = |phase: &str, (budget, current, allocated): (u128, u64, u128), (weight, total): (&str, &str)| {
        let frame = match phase {
            "emission_allocate" => serde_json::json!([{ "phase": phase, "cursor": { "index": 0 } }]),
            _ => serde_json::json!([{ "phase": phase }]),
        };
        let weights = serde_json::json!({ "count": 1, "frontier": [weight_leaf(acct(1), f(weight))] });
        let close = serde_json::json!({
            "open": open, "current": current, "budget": budget.to_string(), "weights": weights,
            "total": total, "allocated": allocated.to_string()
        });
        move |value: &mut serde_json::Value| {
            value["read"] = 1.into();
            value["program"]["frames"] = frame.clone();
            value["program"]["locals"]["emission"] = close.clone();
        }
    };
    // As `closing`, allocating a weight of 1 that is the whole total.
    let allocating = |budget: u128, current: u64, allocated: u128| {
        closing("emission_allocate", (budget, current, allocated), ("1", "0x3b9aca00"))
    };
    let cases: [Edit<'_>; 16] = [
        ("an input chunk past the last", &|value| value["read"] = 1.into()),
        ("a pending input segment past the input", &|value| {
            value["stream"]["pending"] = serde_json::json!([{ "input": { "at": 5, "len": 1_000_000 } }])
        }),
        ("a walk cursor of another kind", &|value| {
            value["program"]["frames"] = serde_json::json!([{ "phase": "stress_markets", "cursor": { "index": 3 } }])
        }),
        ("a halt before the halt's phase", &|value| {
            value["halted"] = serde_json::json!(format!("0x{}", "11".repeat(32)))
        }),
        ("a bounded walk's count past overflow", &|value| {
            value["program"]["frames"] =
                serde_json::json!([{ "phase": "withdrawals", "cursor": { "index": 1 }, "left": u64::MAX }])
        }),
        ("an open chunk past 64 KiB", &|value| {
            value["digest"]["len"] = 70_000.into();
            value["digest"]["in_chunk"] = 65_537.into();
        }),
        ("a unit count at overflow", &|value| value["units"] = u64::MAX.into()),
        ("a fill noted before the command begins", &|value| {
            value["read"] = 1.into();
            value["program"]["frames"] = serde_json::json!([{ "phase": "begin" }]);
            value["filled_accounts"] = serde_json::json!([format!("0x{}", "01".repeat(20))]);
        }),
        ("a command that is not an admin command's last event held back", &|value| {
            value["read"] = 1.into();
            value["program"]["frames"] = serde_json::json!([{ "phase": "prices" }]);
            value["stream"]["earlier"] = serde_json::json!({ "hold_back": true });
        }),
        ("an emission close of a period the engine is not in", &|value| {
            value["read"] = 1.into();
            value["program"]["frames"] = serde_json::json!([{ "phase": "emission_close" }]);
            value["program"]["locals"]["emission"] = serde_json::json!({
                "open": 999, "current": 1000, "budget": "1", "weights": { "count": 0, "frontier": [] },
                "total": "0x0", "allocated": "0"
            });
        }),
        ("an emission close whose weights' frontier is not its count's", &|value| {
            closing("emission_close", (budget, open + 1, 0), ("1", "0x3b9aca00"))(value);
            value["program"]["locals"]["emission"]["weights"]["count"] = 2.into();
        }),
        ("an emission close at a budget other than its period's", &allocating(budget + 1, open + 1, 0)),
        ("an emission close to a period its stamp is not in", &allocating(budget, open + 2, 0)),
        ("an emission allocation past what its budget has left", &allocating(budget, open + 1, 1)),
        (
            "an emission close that allocated past its budget",
            &closing("emission_close", (budget, open + 1, budget + 1), ("1", "0x3b9aca00")),
        ),
        (
            "an emission allocation of a weight past its total",
            &closing("emission_allocate", (budget, open + 1, 0), ("1", "0x0")),
        ),
    ];
    // The engine holds the weight the allocation takes next with the continuation's accumulator, as a step's witness
    // gives it.
    let held = |engine: &mut engine_core::Engine, edit: Edit<'_>, weight: &str| {
        let continuation = altered(edit.1);
        engine.hold_emission_weight(&continuation, 0, acct(1), f(weight));
        engine.step(continuation, &input).map(|(_, report)| report)
    };
    for case in cases {
        assert_eq!(held(&mut engine, case, "1"), Err(StepError::Malformed), "{}", case.0);
    }
    let negative = closing("emission_allocate", (budget, open + 1, 0), ("-1", "0x3b9aca00"));
    let refused = held(&mut engine, ("", &negative), "-1");
    assert_eq!(refused, Err(StepError::Malformed), "an emission allocation of a weight that is not positive");
    // A weight the engine holds with another accumulator than the continuation's.
    let elsewhere = altered(&allocating(budget, open + 1, 0));
    engine.hold_emission_weight(
        &altered(&closing("emission_close", (budget, open + 1, 0), ("2", "0x3b9aca00"))),
        0,
        acct(1),
        f("1"),
    );
    let refused = engine.step(elsewhere, &input).map(|(_, report)| report);
    assert_eq!(refused, Err(StepError::Malformed), "a weight held with another accumulator");
    // An engine decoded from its state holds no weight.
    let unweighed = replayed(&h.log).step(altered(&allocating(budget, open + 1, 0)), &input);
    assert_eq!(unweighed.map(|(_, report)| report), Err(StepError::Unweighed), "an engine that holds no weight");
    let report =
        held(&mut engine, ("", &allocating(budget, open + 1, 0)), "1").expect("an allocation within its budget");
    assert_eq!(engine.entitlement(acct(1)).0, budget, "{report:?}");
}

/// A weighing unit appends the next weight to the close's accumulator, so a continuation whose accumulator is full is
/// refused before the unit weighs anything, and one with room for a weight goes on.
#[test]
fn a_weighing_unit_is_refused_an_accumulator_with_no_room() {
    let mut h = Harness::emitting(1_000_000);
    let [account] = funded(&mut h);
    round_trip(&mut h, &[(account, "1")], "100000", "99900");
    let mut engine = replayed(&h.log);
    let emissions = engine.emissions().expect("emissions are initialised");
    let (open, budget) = (emissions.period, emissions.schedule.budget(emissions.period));
    let tick = Sequenced { seq: h.log.len() as u64, ts: emissions.schedule.period_end(open), cmd: Command::Tick };
    let input = CommandInput::new(tick.clone(), None);
    // A close weighing the account that lost, after `count` weights whose frontier is 32 hashes.
    let weighing = |count: u64| {
        let init = Continuation::init(tick.seq, tick.ts, input.commitment(), true).encode();
        let mut value: serde_json::Value = serde_json::from_slice(&init).unwrap();
        value["read"] = 1.into();
        let frame = serde_json::json!({ "phase": "emission_weigh", "cursor": { "account": acct(0) }, "left": 1 });
        value["program"]["frames"] = serde_json::json!([frame]);
        let frontier = vec![format!("0x{}", "11".repeat(32)); 32];
        value["program"]["locals"]["emission"] = serde_json::json!({
            "open": open, "current": open + 1, "budget": budget.to_string(),
            "weights": { "count": count, "frontier": frontier }, "total": "0x1", "allocated": "0"
        });
        Continuation::decode(&serde_json::to_vec(&value).unwrap()).expect("it decodes")
    };
    let full = (1u64 << 32) - 1;
    let refused = engine.step(weighing(full), &input).map(|(_, report)| report);
    assert_eq!(refused, Err(StepError::Malformed), "a weighing unit with no room in its accumulator");
    let (after, report) = engine.step(weighing(full - 1), &input).expect("a weighing unit with room for one weight");
    assert_eq!(report.phase, Phase::EmissionWeigh);
    let after: serde_json::Value = serde_json::from_slice(&after.encode()).unwrap();
    assert_eq!(after["program"]["locals"]["emission"]["weights"]["count"], full, "the unit fills the accumulator");
}

/// The weights an engine holds belong to the accumulator it built, so a continuation whose frontier commits other
/// weights is refused at the next weighing unit, before the engine extends the weights it holds.
#[test]
fn a_weighing_unit_is_refused_a_frontier_other_than_the_weights_the_engine_holds() {
    let mut h = Harness::emitting(1_000_000);
    let accounts: [_; 2] = funded(&mut h);
    let trades: Vec<_> = accounts.iter().map(|account| (*account, "1")).collect();
    round_trip(&mut h, &trades, "100000", "99900");
    let mut engine = replayed(&h.log);
    let emissions = engine.emissions().expect("emissions are initialised");
    let tick =
        Sequenced { seq: h.log.len() as u64, ts: emissions.schedule.period_end(emissions.period), cmd: Command::Tick };
    let input = CommandInput::new(tick.clone(), None);
    let mut continuation = Continuation::init(tick.seq, tick.ts, input.commitment(), true);
    loop {
        let report;
        (continuation, report) = engine.step(continuation, &input).expect("a unit");
        if report.phase == Phase::EmissionWeigh {
            break;
        }
    }
    let mut value: serde_json::Value = serde_json::from_slice(&continuation.encode()).unwrap();
    assert_eq!(value["program"]["locals"]["emission"]["weights"]["count"], 1, "the first account is weighed");
    value["program"]["locals"]["emission"]["weights"]["frontier"][0] = serde_json::json!(weight_leaf(acct(9), f("1")));
    let forged = Continuation::decode(&serde_json::to_vec(&value).unwrap()).expect("it decodes");
    let refused = engine.step(forged, &input).map(|(_, report)| report);
    assert_eq!(refused, Err(StepError::Malformed), "a frontier other than the weights the engine holds");
    engine.step(continuation, &input).expect("the genuine continuation goes on");
}

/// The pass takes one markout a unit, each its own entry, and a last unit finds the front not yet due.
#[test]
fn the_markout_pass_takes_one_markout_a_unit() {
    let mut h = Harness::emitting(1_000_000);
    let accounts: [_; 3] = funded(&mut h);
    h.price(BTC, "100000");
    for account in accounts {
        h.market_order(account, BTC, Side::Buy, "1", "100000");
    }
    h.advance(60_000);
    h.price(BTC, "100000");
    let (last, before) = h.log.split_last().expect("commands");
    let mut engine = replayed(before);
    let input = CommandInput::new(last.clone(), None);
    let mut continuation = Continuation::init(last.seq, last.ts, input.commitment(), true);
    let mut markouts = Vec::new();
    while continuation.halted().is_none() {
        let report;
        (continuation, report) = engine.step(continuation, &input).expect("a unit");
        if report.phase == Phase::Markouts && !report.drain {
            markouts.push(report.reads);
        }
    }
    assert_eq!(markouts.len(), 4, "{markouts:?}");
    for reads in markouts {
        let queue = UnitReads { reads: reads.reads.into_iter().filter(|read| read.collection == "markouts").collect() };
        assert!(queue.reads.iter().all(|read| matches!(read.mode, ReadMode::First | ReadMode::Len)), "{queue:?}");
        assert_eq!(queue.entries(), 1, "{queue:?}");
    }
}

/// No engine code takes events back but through the sink's declared buffers: every event sink is `Events`, which
/// only appends but for an admin command's last event and a multi-order's group (`event/sink.rs`).
#[test]
fn no_engine_code_rewrites_events_outside_a_declared_buffer() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut offenders = Vec::new();
    visit(&src, &mut |path, text| {
        let sink = path.ends_with("event/sink.rs");
        for (number, line) in text.lines().enumerate() {
            let raw_sink = line.contains("&mut Vec<Event>");
            let rewrite = [".pop()", ".truncate(", ".insert(", ".remove(", ".retain(", ".drain(", ".clear()"]
                .iter()
                .any(|call| line.contains(&format!("events{call}")));
            if raw_sink || (rewrite && !sink) {
                offenders.push(format!("{}:{}: {}", path.display(), number + 1, line.trim()));
            }
        }
    });
    assert!(offenders.is_empty(), "event rewrites outside the declared buffers:\n{}", offenders.join("\n"));
}

// ── Helpers ──

/// A named change to a continuation's JSON encoding.
type Edit<'a> = (&'a str, &'a dyn Fn(&mut serde_json::Value));

/// The latest version's book with ten crypto markets listed and priced at 100, eight of them as BTC is listed, and
/// client 1 funded.
fn ten_markets() -> (Harness, common::Client, Vec<MarketId>) {
    let listed: Vec<MarketId> = (11..19).collect();
    let genesis = genesis_listing(ProtocolVersion::LATEST, globex(vec![]), (750, 0), params_with(pairs(100)), &listed);
    let mut h = genesis;
    let a = client(&mut h, 1, "1000000");
    let markets: Vec<MarketId> = [BTC, ETH].into_iter().chain(listed).collect();
    markets.iter().for_each(|market| drop(h.price(*market, "100")));
    (h, a, markets)
}

/// Calls `each` with every Rust source file under `dir` but tests, and its text.
fn visit(dir: &Path, each: &mut impl FnMut(&Path, &str)) {
    for entry in fs::read_dir(dir).expect("a source directory") {
        let path = entry.expect("an entry").path();
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        if path.is_dir() {
            if name != "tests" {
                visit(&path, each);
            }
        } else if name.ends_with(".rs") && name != "tests.rs" && !name.ends_with("_tests.rs") {
            each(&path, &fs::read_to_string(&path).expect("a source file"));
        }
    }
}
