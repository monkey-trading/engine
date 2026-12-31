//! A settlement as micro-steps: each expiry past marked in a unit before anyone is paid, each holder paid in a unit,
//! then each holder paid that is flat and owes settled, its bets sold back one a unit before what it still owes is
//! written off, whole and unit by unit to the same events, root and entry digest; and a settlement no unit can go on
//! from refused before it changes anything. A close-out that leaves its account flat and owing sells its bets the same
//! way.

use super::settlement::{expiry_of, straddling};
use super::trading::{buy, f, market_ready, sell};
use super::*;
use chrono::{TimeZone, Utc};
use common::ETH;
use common::binaries::{holder, write_holders_with};
use common::close_spread::{attest, fund, trade};
use common::micro::{apply_both_ways, at_phase, copy, with_walk};
use engine_core::Engine;
use engine_core::binary::BinarySettled;
use engine_core::command::{Command, Sequenced};
use engine_core::machine::{CommandInput, Continuation, Phase, StepError};
use engine_core::types::{AccountId, Millis, Side};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const MINUTE_MS: i64 = 60_000;
/// A named edit of a continuation's encoding.
type Edit<'a> = (&'a str, &'a dyn Fn(&mut Value));
const DAY_MS: i64 = 24 * 60 * MINUTE_MS;
/// A quote prices for a second in these tests' markets, so a window is priced a second at a time.
const SECOND_MS: i64 = 1_000;
/// The accounts written in beside the client.
const HOLDERS: u64 = 6;
/// The written holder that owes 50 USD, flat.
const DEBTOR: u64 = 2;

/// The latest version's book on a Wednesday with BTC's ladders listed at 100,000 and `HOLDERS` accounts written in
/// beside the client, each holding yes in `low`, a Thursday daily strike below the index, and no in `above`, one above
/// it, as the client does; the debtor owes, and holds yes in two Friday weekly strikes besides. BTC is priced through
/// Thursday's window to its expiry, the volatility level set again just before it so the weeklies are quoted.
/// Thursday's expiry and its two strikes.
pub(super) fn settling() -> (Harness, Millis, [MarketId; 2]) {
    settling_owing("50")
}

/// `settling`, the debtor owing `owed` USD.
fn settling_owing(owed: &str) -> (Harness, Millis, [MarketId; 2]) {
    let (mut h, client) = launched_at(ProtocolVersion::LATEST, params());
    h.advance_to(Utc.with_ymd_and_hms(2026, 10, 28, 8, 30, 0).unwrap().timestamp_millis());
    h.price(BTC, "100000");
    set_level(&mut h, LEVEL);
    let (below, above) = straddling(&h);
    let thursday = expiry_of(&h, below);
    let of = |h: &Harness, kind, at| -> Vec<MarketId> {
        ladder(h, kind).into_iter().filter(|id| expiry_of(h, *id) == at).collect()
    };
    let daily = of(&h, ExpiryKind::Daily, thursday);
    let low = daily[daily.iter().position(|id| *id == below).expect("listed") - 1];
    let weekly = of(&h, ExpiryKind::Weekly, thursday + 24 * 60 * MINUTE_MS);
    let [first, second] = [weekly[weekly.len() / 2], weekly[weekly.len() / 2 + 1]];
    for market in [low, first, second] {
        buy(&mut h, &client, market, "10");
    }
    sell(&mut h, &client, above, "10");
    let holding = |id| h.engine.accounts()[&client.account].binaries[&id];
    let held = [(low, holding(low)), (above, holding(above))];
    let bets = [(first, holding(first)), (second, holding(second))];
    let holdings = |n| if n == DEBTOR { [held, bets].concat() } else { held.to_vec() };
    let balance = |n| if n == DEBTOR { -f(owed) } else { f("1000") };
    write_holders_with(&mut h, client.account, HOLDERS, holdings, balance);
    h.advance_to(thursday - 31 * MINUTE_MS);
    h.price(BTC, "100000");
    while h.ts < thursday {
        h.advance_to((h.ts + SECOND_MS).min(thursday));
        h.price(BTC, "100000");
        if h.ts == thursday - 30 * SECOND_MS {
            set_level(&mut h, LEVEL);
        }
    }
    (h, thursday, [low, above])
}

#[test]
fn a_settlement_pays_a_holder_a_unit_and_sells_a_debtors_bets_one_a_unit() {
    let (mut h, thursday, strikes) = settling();
    let debtor = AccountId(holder(DEBTOR));
    let markets = h.engine.markets().len() as u64;
    let ts = thursday + 250;
    // Unit by unit, each unit from the continuation's encoding: the debtor's sales, unit by unit.
    let mut engine = copy(&h.engine);
    let input = CommandInput::new(Sequenced { seq: h.log.len() as u64, ts, cmd: Command::Tick }, None);
    let mut continuation = Continuation::init(input.sequenced().seq, ts, input.commitment(), true);
    let (mut sales, mut payouts) = (Vec::new(), Vec::new());
    while continuation.halted().is_none() {
        let resumed = Continuation::decode(&continuation.encode()).expect("it decodes");
        let report;
        (continuation, report) = engine.step(resumed, &input).expect("an honest unit");
        let sold = report.events.iter().filter(|e| matches!(e, Event::BinaryFilled(fill) if fill.account == debtor));
        sales.extend(Some(sold.count()).filter(|count| *count > 0));
        payouts.extend(Some(engine.take_derived().binary_payouts.len()).filter(|count| *count > 0));
    }
    // A unit a holder: each of the two strikes pays the client and the written holders.
    assert_eq!(payouts, vec![1; 2 * (HOLDERS as usize + 1)], "each holder is paid in a unit of its own");
    // A unit a bet: the debtor's first payout leaves it owing, flat, while it holds both weeklies.
    assert_eq!(sales, [1, 1], "each of the debtor's bets is sold in a unit of its own");
    let (events, units) = apply_both_ways(&mut h.engine, ts, Command::Tick, true);
    let settled: Vec<&BinarySettled> = events
        .iter()
        .filter_map(|event| if let Event::BinarySettled(settled) = event { Some(settled) } else { None })
        .filter(|settled| strikes.contains(&settled.market))
        .collect();
    assert_eq!(settled.len(), 2);
    assert!(settled.iter().all(|settled| settled.holders == HOLDERS + 1 && settled.remaining == 0), "{settled:?}");
    let left = &h.engine.accounts()[&debtor];
    assert!(left.binaries.is_empty() && !left.balance.is_negative(), "sold, paid and written off: {left:?}");
    // No unit reads more than every market and a few entries of its own holder.
    assert!(units.largest_read_in[&Phase::Binaries] <= markets + 8, "{:?}", units.largest_read_in);
}

#[test]
fn a_settlement_marks_one_expiry_a_unit_before_it_pays_anyone() {
    let (mut h, client) = launched_at(ProtocolVersion::LATEST, params());
    h.advance_to(Utc.with_ymd_and_hms(2026, 10, 28, 8, 30, 0).unwrap().timestamp_millis());
    h.price(BTC, "100000");
    set_level(&mut h, LEVEL);
    let (below, _) = straddling(&h);
    let thursday = expiry_of(&h, below);
    buy(&mut h, &client, below, "10");
    // Thursday's window priced to its expiry, then three days with no `Tick`, each listing the next daily ladder.
    h.advance_to(thursday - 31 * MINUTE_MS);
    while h.ts < thursday {
        h.price(BTC, "100000");
        h.advance_to((h.ts + SECOND_MS).min(thursday));
    }
    h.price(BTC, "100000");
    for day in 1..=3 {
        h.advance_to(thursday + day * DAY_MS + 30 * MINUTE_MS);
        h.price(BTC, "100000");
        set_level(&mut h, LEVEL);
    }
    let ts = h.ts + 250;
    let due: BTreeSet<(Millis, ExpiryKind)> = h
        .engine
        .markets()
        .values()
        .filter_map(|market| market.spec.binary.as_ref().filter(|binary| binary.expiry_ms <= ts))
        .map(|binary| (binary.expiry_ms, binary.kind))
        .collect();
    // The level is stale through Thursday's window, so Friday's daily never lists.
    assert_eq!(due.len(), 4, "Thursday's, Saturday's and Sunday's dailies and Friday's weekly: {due:?}");
    let thursdays: Vec<MarketId> =
        ladder(&h, ExpiryKind::Daily).into_iter().filter(|id| expiry_of(&h, *id) == thursday).collect();
    // Unit by unit: the expiry each unit leaves marked last, while the marking runs, and what each unit pays.
    let mut engine = copy(&h.engine);
    let input = CommandInput::new(Sequenced { seq: h.log.len() as u64, ts, cmd: Command::Tick }, None);
    let mut continuation = Continuation::init(input.sequenced().seq, ts, input.commitment(), true);
    let mut marked: Vec<Value> = Vec::new();
    while continuation.halted().is_none() {
        let resumed = Continuation::decode(&continuation.encode()).expect("it decodes");
        let report;
        (continuation, report) = engine.step(resumed, &input).expect("an honest unit");
        let locals: Value = serde_json::from_slice(&continuation.encode()).expect("it encodes as JSON");
        let after = &locals["program"]["locals"]["binaries"]["marking"]["after"];
        let paid = engine.take_derived().binary_payouts.len();
        if after.is_null() {
            continue;
        }
        assert_eq!(paid, 0, "no holder is paid while the marking runs");
        assert!(!report.events.iter().any(|event| matches!(event, Event::BinarySettled(_))), "{:?}", report.events);
        assert_ne!(marked.last(), Some(after), "each unit of the marking marks an expiry");
        marked.push(after.clone());
        if marked.len() == 1 {
            let marks: Vec<_> = thursdays.iter().map(|id| engine.markets()[id].mark).collect();
            let paid_out = [Some(Fixed::ZERO), Some(Fixed::from_int(1))];
            assert!(marks.iter().all(|mark| paid_out.contains(mark)), "Thursday's strikes marked first: {marks:?}");
        }
    }
    let in_order: Vec<Value> = due.iter().map(|(expiry, kind)| json!([BTC, expiry, kind])).collect();
    assert_eq!(marked, in_order, "an expiry a unit, by underlying, time and kind");
    let (events, _) = apply_both_ways(&mut h.engine, ts, Command::Tick, true);
    assert!(events.iter().any(|event| matches!(event, Event::BinarySettled(settled) if settled.market == below)));
    assert!(h.engine.markets().values().all(|market| market.spec.binary.as_ref().is_none_or(|b| b.expiry_ms > ts)));
}

#[test]
fn before_v109_a_settlement_that_marks_is_refused() {
    let (mut h, _) = launched_at(ProtocolVersion::V108, params());
    set_level(&mut h, LEVEL);
    let mut engine = copy(&h.engine);
    let input = CommandInput::new(Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: Command::Tick }, None);
    let honest = at_phase(&mut engine, &input, Phase::Binaries);
    let root = engine.state_root();
    let refused = engine.step(with_walk(&honest, "binaries", &json!({ "budget": 1, "marking": {} })), &input);
    assert_eq!(refused.map(|(_, report)| report), Err(StepError::Malformed), "a marking before V109");
    assert_eq!(engine.state_root(), root, "the refusal changes nothing");
    engine.step(with_walk(&honest, "binaries", &json!({ "budget": 1 })), &input).expect("a settlement with no marking");
}

#[test]
fn a_settlement_no_unit_can_go_on_from_is_refused() {
    let (h, thursday, [low, _]) = settling();
    let mut engine = copy(&h.engine);
    let ts = thursday + 250;
    let input = CommandInput::new(Sequenced { seq: h.log.len() as u64, ts, cmd: Command::Tick }, None);
    let honest = at_phase(&mut engine, &input, Phase::Binaries);
    let root = engine.state_root();
    let expiry = |at: Millis| json!({ "due": [BTC, at, "daily"], "void": false, "average": "100000", "settled": true });
    let strike = |market: MarketId, step: Value| json!({ "market": market, "yes": true, "step": step });
    let payouts =
        |paid: &str, frontier: Value| json!({ "payouts": { "paid": paid, "payouts": frontier, "debtors": [] } });
    let settlement = |strike: Value| json!({ "budget": 50_000, "expiry": expiry(thursday), "strike": strike });
    // The debts of a strike with holders left come once the budget is spent.
    let spent = |strike: Value| json!({ "budget": 0, "expiry": expiry(thursday), "strike": strike });
    let fresh = payouts("0", json!({}));
    let debts = |debtors: Value, at: u64, debt: Value| json!({ "debts": { "settled": false, "debtors": debtors, "at": at, "debt": debt } });
    let debtor = AccountId(holder(DEBTOR));
    let near_overflow = Fixed::from_raw(i128::MAX / 2).to_string();
    // A tree at `u64::MAX` leaves, a subtree for each bit of the count, which one more leaf would overflow.
    let full = json!({ "count": u64::MAX, "peaks": vec![format!("0x{}", "0".repeat(64)); 64] });
    let marked = |after: Value| json!({ "budget": 1, "marking": { "after": after } });
    let cases: [(&str, Value); 12] = [
        ("an expiry whose window is not held", json!({ "budget": 1, "expiry": expiry(thursday + 1) })),
        ("an expiry settled while the marking runs", json!({ "budget": 1, "marking": {}, "expiry": expiry(thursday) })),
        ("a marking past an expiry whose window is not held", marked(json!([BTC, thursday + 1, "daily"]))),
        ("a marking past an expiry still to come", marked(json!([BTC, thursday + DAY_MS, "weekly"]))),
        ("a strike with no expiry", json!({ "budget": 1, "strike": strike(low, fresh.clone()) })),
        ("a strike that is not one of its expiry's", settlement(strike(BTC, fresh.clone()))),
        ("payouts whose tree is not a frontier", settlement(strike(low, payouts("0", json!({ "count": 3 }))))),
        ("payouts whose tree has no room for another leaf", settlement(strike(low, payouts("0", full)))),
        ("payouts whose sum is near overflow", settlement(strike(low, payouts(&near_overflow, json!({}))))),
        ("a debt past those the strike leaves", spent(strike(low, debts(json!([]), 1, Value::Null)))),
        ("debts whose next debtor still holds the strike", spent(strike(low, debts(json!([debtor]), 0, Value::Null)))),
        (
            "an unsettled strike's debts before its budget is spent",
            settlement(strike(low, debts(json!([]), 0, Value::Null))),
        ),
    ];
    for (case, walk) in cases {
        let refused = engine.step(with_walk(&honest, "binaries", &walk), &input).map(|(_, report)| report);
        assert_eq!(refused, Err(StepError::Malformed), "{case}");
        assert_eq!(engine.state_root(), root, "{case} changes nothing");
    }
    engine.step(with_walk(&honest, "binaries", &settlement(strike(low, fresh))), &input).expect("a strike to pay");
}

/// A settlement's debt part-way through its sale that no unit leaves is refused, each case editing the honest
/// continuation in the one field it names, while that continuation resumes.
#[test]
fn a_settlements_debt_no_unit_can_go_on_from_is_refused() {
    let (h, thursday, _) = settling();
    let (mut engine, input, taken) = selling(&h, thursday);
    fn debts(value: &mut Value) -> &mut Value {
        &mut value["program"]["locals"]["binaries"]["strike"]["step"]["debts"]
    }
    let sale = &taken["program"]["locals"]["binaries"]["strike"]["step"]["debts"]["debt"]["sale"];
    let tried: MarketId = serde_json::from_value(sale["after"].clone()).expect("a market tried");
    let held: Vec<MarketId> = engine.accounts()[&AccountId(holder(DEBTOR))].binaries.keys().copied().collect();
    let next = *held.iter().find(|market| **market > tried).expect("a bet left to sell");
    let other = serde_json::to_value(AccountId(holder(1))).expect("an account encodes");
    let root = engine.state_root();
    let cases: [Edit<'_>; 6] = [
        ("a debt whose sale has not begun", &|value| debts(value)["debt"]["sale"] = Value::Null),
        ("a sale that tried no market", &|value| debts(value)["debt"]["sale"] = json!({})),
        ("a sale that tried a market other than a binary", &|value| debts(value)["debt"]["sale"]["after"] = BTC.into()),
        ("a sale past a bet it would sell back", &|value| debts(value)["debt"]["sale"]["after"] = next.into()),
        ("a debt of another account than the next", &|value| debts(value)["debt"]["account"] = other.clone()),
        ("a strike with holders left that is no longer listed", &|value| {
            debts(value)["settled"] = false.into();
            value["program"]["locals"]["binaries"]["budget"] = 0.into();
        }),
    ];
    for (case, edit) in cases {
        let mut value = taken.clone();
        edit(&mut value);
        let forged = Continuation::decode(&serde_json::to_vec(&value).unwrap()).expect("it decodes");
        assert_eq!(engine.step(forged, &input).map(|(_, report)| report), Err(StepError::Malformed), "{case}");
        assert_eq!(engine.state_root(), root, "{case} changes nothing");
    }
    let honest = Continuation::decode(&serde_json::to_vec(&taken).unwrap()).expect("it decodes");
    engine.step(honest, &input).expect("the sale as a unit leaves it resumes");
}

/// A debtor whose first bet sold back paid what it owed goes on selling the rest, so a debt part-way through its sale is
/// admitted for an account that owes nothing. A sale's proceeds raise the balance it began below zero and the bets it
/// sold leave the account, so an account whose sale never began reads the same (`Engine::debt_under_way`).
#[test]
fn a_debt_part_way_through_its_sale_resumes_once_the_account_owes_nothing() {
    let (h, thursday, _) = settling_owing("12");
    let (mut engine, input, taken) = selling(&h, thursday);
    let acct = &engine.accounts()[&AccountId(holder(DEBTOR))];
    assert!(acct.positions.is_empty() && !acct.balance.is_negative() && !acct.binaries.is_empty(), "{acct:?}");
    let honest = Continuation::decode(&serde_json::to_vec(&taken).unwrap()).expect("it decodes");
    engine.step(honest, &input).expect("an honest sale part-way through resumes");
}

/// The engine, the input and the continuation's encoding at the first unit boundary of the Tick that settles Thursday's
/// expiry, stepped from `h`, where the debtor's sale has tried a bet.
fn selling(h: &Harness, thursday: Millis) -> (Engine, CommandInput, Value) {
    let mut engine = copy(&h.engine);
    let ts = thursday + 250;
    let input = CommandInput::new(Sequenced { seq: h.log.len() as u64, ts, cmd: Command::Tick }, None);
    let mut continuation = Continuation::init(input.sequenced().seq, ts, input.commitment(), true);
    loop {
        continuation = engine.step(continuation, &input).expect("an honest unit").0;
        let value: Value = serde_json::from_slice(&continuation.encode()).expect("an encoding");
        let sale = &value["program"]["locals"]["binaries"]["strike"]["step"]["debts"]["debt"]["sale"];
        if sale["after"].is_number() {
            return (engine, input, value);
        }
        assert!(continuation.halted().is_none(), "the debtor's sale never began");
    }
}

/// A close-out that leaves its account flat and owing sells its two bets back one a unit, then writes off what it still
/// owes, whole and unit by unit to the same events, root and entry digest. A debt no unit leaves is refused: a sale
/// while the account holds a position, and on the account flat, a sale not begun, one that tried no market and one
/// that tried a market other than a binary; while the account between its closes, the account flat and the sale as a
/// unit leaves it each resume.
#[test]
fn a_close_out_sells_a_flat_debtors_bets_one_a_unit() {
    let (mut h, _, _) = market_ready();
    let (below, above) = straddling(&h);
    let client = Client { expires_at: h.ts + 3_600_000, ..Client::new(0x41) };
    attest(&mut h, &client);
    fund(&mut h, &client, "100000");
    // Longs of 5 BTC and 10 ETH, then a yes below the index and a no above it, which a gap down in BTC to 60000
    // leaves owing once both longs close.
    trade(&mut h, &client, BTC, Side::Buy, "5", "100000");
    h.price(ETH, "4000");
    trade(&mut h, &client, ETH, Side::Buy, "10", "4000");
    let ask = h.engine.binary_quote(below).expect("quoted").ask;
    assert!(trade(&mut h, &client, below, Side::Buy, "20000", &ask.to_string()).iter().any(sold_by(&client)));
    let bid = h.engine.binary_quote(above).expect("quoted").bid;
    assert!(trade(&mut h, &client, above, Side::Sell, "20000", &bid.to_string()).iter().any(sold_by(&client)));
    h.price(ETH, "4000");
    let before = copy(&h.engine);
    let events = h.price(BTC, "60000");
    assert_eq!(events.iter().filter(|&event| sold_by(&client)(event)).count(), 2, "both bets sold back: {events:?}");
    assert!(events.iter().any(|event| matches!(event, Event::BadDebt { account, .. } if *account == client.account)));
    let gap = h.log.last().expect("the gap").clone();
    let (whole, _) = apply_both_ways(&mut copy(&before), gap.ts, gap.cmd.clone(), true);
    assert_eq!(whole, events);
    let input = CommandInput::new(gap, None);
    let account = json!(client.account);
    let ours = |top: &Value| top["close_out"]["account"] == account && top["close_out"]["debt"].is_null();
    let holds = |engine: &Engine| !engine.accounts()[&client.account].positions.is_empty();
    // A unit a bet: the close-out yields with its sale under way after each.
    let selling = |top: &Value| top["close_out"]["account"] == account && top["close_out"]["debt"]["sale"].is_object();
    assert_eq!(boundaries(&before, &input, selling), 2, "each bet sold in a unit of its own");
    // Between the longs' closes, the account holding one of them and both bets.
    let (mut engine, taken) = at_boundary(&before, &input, |top, engine| ours(top) && holds(engine));
    let cases = [("a sale while the account holds a position", json!({ "after": below }))];
    refuses_debts(&mut engine, &input, &taken, &cases);
    // Just after the second close, the account flat and owing, holding both bets.
    let (mut engine, taken) = at_boundary(&before, &input, |top, engine| ours(top) && !holds(engine));
    let cases = [
        ("a debt whose sale has not begun", Value::Null),
        ("a sale that tried no market", json!({})),
        ("a sale that tried a market other than a binary", json!({ "after": BTC })),
    ];
    refuses_debts(&mut engine, &input, &taken, &cases);
    let (mut engine, taken) = at_boundary(&before, &input, |top, _| selling(top));
    refuses_debts(&mut engine, &input, &taken, &[]);
}

/// Steps `engine` from `taken` with each case's sale as the debt of the close-out on top, checking each is refused with
/// nothing changed, then from `taken` itself.
fn refuses_debts(engine: &mut Engine, input: &CommandInput, taken: &Value, cases: &[(&str, Value)]) {
    let root = engine.state_root();
    for (case, sale) in cases {
        let mut value = taken.clone();
        let top = value["program"]["work"].as_array_mut().and_then(|work| work.last_mut()).expect("a walk");
        let account = top["close_out"]["account"].clone();
        top["close_out"]["debt"] = json!({ "account": account, "sale": sale });
        let continuation = Continuation::decode(&serde_json::to_vec(&value).unwrap()).expect("it decodes");
        assert_eq!(engine.step(continuation, input).map(|(_, report)| report), Err(StepError::Malformed), "{case}");
        assert_eq!(engine.state_root(), root, "{case} changes nothing");
    }
    let continuation = Continuation::decode(&serde_json::to_vec(taken).unwrap()).expect("it decodes");
    engine.step(continuation, input).expect("the continuation as taken resumes");
}

/// Whether an event is a fill of `client`'s bets.
fn sold_by(client: &Client) -> impl Fn(&Event) -> bool + '_ {
    move |event| matches!(event, Event::BinaryFilled(fill) if fill.account == client.account)
}

/// How many unit boundaries of `input`'s command, stepped from `before`, have a walk on top that `pick` picks.
fn boundaries(before: &Engine, input: &CommandInput, pick: impl Fn(&Value) -> bool) -> usize {
    let mut engine = copy(before);
    let sequenced = input.sequenced();
    let mut continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), true);
    let mut picked = 0;
    while continuation.halted().is_none() {
        continuation = engine.step(continuation, input).expect("an honest unit").0;
        let value: Value = serde_json::from_slice(&continuation.encode()).expect("an encoding");
        picked += usize::from(value["program"]["work"].as_array().and_then(|work| work.last()).is_some_and(&pick));
    }
    picked
}

/// The engine and the continuation's encoding at the first unit boundary of `input`'s command, stepped from `before`,
/// whose walk on top and engine `pick` picks.
fn at_boundary(before: &Engine, input: &CommandInput, pick: impl Fn(&Value, &Engine) -> bool) -> (Engine, Value) {
    let mut engine = copy(before);
    let sequenced = input.sequenced();
    let mut continuation = Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), true);
    loop {
        continuation = engine.step(continuation, input).expect("an honest unit").0;
        let value: Value = serde_json::from_slice(&continuation.encode()).expect("an encoding");
        if value["program"]["work"].as_array().and_then(|work| work.last()).is_some_and(|top| pick(top, &engine)) {
            return (engine, value);
        }
        assert!(continuation.halted().is_none(), "the command has no such boundary");
    }
}
