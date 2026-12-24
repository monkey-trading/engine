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
use engine_core::machine::{CommandInput, Phase, StepError};
use engine_core::types::{AccountId, Millis};
use serde_json::{Value, json};

const MINUTE_MS: i64 = 60_000;
/// A quote prices for a second in these tests' markets, so a window is priced a second at a time.
const SECOND_MS: i64 = 1_000;
/// The accounts written in beside the client.
const HOLDERS: u64 = 6;
/// The written holder that owes 50 USD, flat.
const DEBTOR: u64 = 2;

/// The latest version's book on a Thursday with BTC's ladders listed at 100,000 and `HOLDERS` accounts written in
/// beside the client, each holding yes in `low`, a Friday daily strike below the index, and no in `above`, one above
/// it, as the client does, the debtor owing; BTC priced through Friday's window to its expiry. Friday's expiry and the
/// two strikes.
fn settling() -> (Harness, Millis, [MarketId; 2]) {
    let (mut h, client) = launched_at(ProtocolVersion::LATEST, params());
    h.advance_to(Utc.with_ymd_and_hms(2026, 10, 29, 7, 30, 0).unwrap().timestamp_millis());
    h.price(BTC, "100000");
    set_level(&mut h, LEVEL);
    let (below, above) = straddling(&h);
    let friday = expiry_of(&h, below);
    let daily: Vec<MarketId> =
        ladder(&h, ExpiryKind::Daily).into_iter().filter(|id| expiry_of(&h, *id) == friday).collect();
    let low = daily[daily.iter().position(|id| *id == below).expect("listed") - 1];
    buy(&mut h, &client, low, "10");
    sell(&mut h, &client, above, "10");
    let holding = |id| h.engine.accounts()[&client.account].binaries[&id];
    let held = [(low, holding(low)), (above, holding(above))];
    let balance = |n| if n == DEBTOR { f("-50") } else { f("1000") };
    write_holders_with(&mut h, client.account, HOLDERS, |_| held.to_vec(), balance);
    h.advance_to(friday - 31 * MINUTE_MS);
    h.price(BTC, "100000");
    while h.ts < friday {
        h.advance_to((h.ts + SECOND_MS).min(friday));
        h.price(BTC, "100000");
    }
    (h, friday, [low, above])
}

#[test]
fn a_settlement_pays_a_holder_a_unit_and_settles_each_debt_after_its_strike_one_bet_a_unit() {
    let (mut h, friday, strikes) = settling();
    let debtor = AccountId(holder(DEBTOR));
    let markets = h.engine.markets().len() as u64;
    let (events, units) = apply_both_ways(&mut h.engine, friday + 250, Command::Tick, true);
    let settled: Vec<&BinarySettled> = events
        .iter()
        .filter_map(|event| if let Event::BinarySettled(settled) = event { Some(settled) } else { None })
        .filter(|settled| strikes.contains(&settled.market))
        .collect();
    assert!(settled.iter().all(|settled| settled.holders == HOLDERS + 1 && settled.remaining == 0), "{settled:?}");
    // The debtor's first payout leaves it owing while it holds the other strike, which the walk tries and cannot sell
    // past its cut-off; its second leaves no bet, and what it still owes is written off.
    let written_off: Vec<&Event> =
        events.iter().filter(|event| matches!(event, Event::BadDebt { account, .. } if *account == debtor)).collect();
    assert_eq!(written_off, [&Event::BadDebt { account: debtor, amount: f("30") }]);
    // A unit a holder of each strike, and more for the strikes' outcomes and the debts.
    let holders = 2 * (HOLDERS as usize + 1);
    assert!(units.units_in(Phase::Binaries) > holders, "{} units", units.units_in(Phase::Binaries));
    // No unit reads more than every market and a few entries of its own holder.
    assert!(units.largest_read_in[&Phase::Binaries] <= markets + 8, "{:?}", units.largest_read_in);
}

#[test]
fn a_settlement_no_unit_can_go_on_from_is_refused() {
    let (h, friday, [low, _]) = settling();
    let mut engine = copy(&h.engine);
    let ts = friday + 250;
    let input = CommandInput::new(Sequenced { seq: h.log.len() as u64, ts, cmd: Command::Tick }, None);
    let honest = at_phase(&mut engine, &input, Phase::Binaries);
    let root = engine.state_root();
    let expiry = |at: Millis| json!({ "due": [BTC, at, "daily"], "void": false, "average": "100000", "settled": true });
    let strike = |market: MarketId, step: Value| json!({ "market": market, "yes": true, "step": step });
    let payouts =
        |paid: &str, frontier: Value| json!({ "payouts": { "paid": paid, "payouts": frontier, "debtors": [] } });
    let settlement = |strike: Value| json!({ "budget": 50_000, "expiry": expiry(friday), "strike": strike });
    let fresh = payouts("0", json!({}));
    let debts = |debtors: Value, at: u64, debt: Value| json!({ "debts": { "settled": false, "debtors": debtors, "at": at, "debt": debt } });
    let debtor = AccountId(holder(DEBTOR));
    let near_overflow = Fixed::from_raw(i128::MAX / 2).to_string();
    let cases: [(&str, Value); 7] = [
        ("an expiry whose window is not held", json!({ "budget": 1, "expiry": expiry(friday + 1) })),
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
