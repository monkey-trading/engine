//! A settlement as micro-steps: each holder paid in a unit, then each holder paid that is flat and owes settled, its
//! bets sold back one a unit before what it still owes is written off, whole and unit by unit to the same events,
//! root and entry digest; and a settlement no unit can go on from refused before it changes anything.

use super::settlement::{expiry_of, straddling};
use super::trading::{buy, f, sell};
use super::*;
use chrono::{TimeZone, Utc};
use common::binaries::{holder, write_holders_with};
use common::micro::{apply_both_ways, at_phase, copy, with_walk};
use engine_core::binary::BinarySettled;
use engine_core::command::{Command, Sequenced};
use engine_core::machine::{CommandInput, Continuation, Phase, StepError};
use engine_core::types::{AccountId, Millis};
use serde_json::{Value, json};

const MINUTE_MS: i64 = 60_000;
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
fn settling() -> (Harness, Millis, [MarketId; 2]) {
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
    let balance = |n| if n == DEBTOR { f("-50") } else { f("1000") };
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
    let fresh = payouts("0", json!({}));
    let debts = |debtors: Value, at: u64, debt: Value| json!({ "debts": { "settled": false, "debtors": debtors, "at": at, "debt": debt } });
    let debtor = AccountId(holder(DEBTOR));
    let near_overflow = Fixed::from_raw(i128::MAX / 2).to_string();
    let cases: [(&str, Value); 7] = [
        ("an expiry whose window is not held", json!({ "budget": 1, "expiry": expiry(thursday + 1) })),
        ("a strike with no expiry", json!({ "budget": 1, "strike": strike(low, fresh.clone()) })),
        ("a strike that is not one of its expiry's", settlement(strike(BTC, fresh.clone()))),
        ("payouts whose tree is not a frontier", settlement(strike(low, payouts("0", json!({ "count": 3 }))))),
        ("payouts whose sum is near overflow", settlement(strike(low, payouts(&near_overflow, json!({}))))),
        ("a debt past those the strike leaves", settlement(strike(low, debts(json!([]), 1, Value::Null)))),
        (
            "a debt of another account than the next",
            settlement(strike(low, debts(json!([debtor]), 0, json!({ "account": AccountId([9; 20]) })))),
        ),
    ];
    for (case, walk) in cases {
        let refused = engine.step(with_walk(&honest, "binaries", &walk), &input).map(|(_, report)| report);
        assert_eq!(refused, Err(StepError::Malformed), "{case}");
        assert_eq!(engine.state_root(), root, "{case} changes nothing");
    }
    engine.step(with_walk(&honest, "binaries", &settlement(strike(low, fresh))), &input).expect("a strike to pay");
}
