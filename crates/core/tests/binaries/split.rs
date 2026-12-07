//! From `V109` an expiry settles in `Tick`s, each paying at most `MAX_BINARY_PAYOUTS_PER_COMMAND` holders, in order of
//! expiry, strike and account: a strike part paid stays listed with its book counting the holders left and, unless the
//! expiry is void, its mark at what it pays, so the house's NAV and the exit read the same whichever command pays a
//! holder. Before `V109` the first command at the expiry settles it whole, a price included.

use std::collections::{BTreeMap, BTreeSet};

use super::settlement::{expiry_of, straddling};
use super::trading::{buy, f, sell};
use super::*;
use chrono::{TimeZone, Utc};
use common::ETH;
use common::binaries::write_holders_with;
use engine_core::binary::{BinaryPayoutRow, BinarySettled, MAX_BINARY_PAYOUTS_PER_COMMAND, PayoutsTree, VolChange};
use engine_core::command::{AdminCommand, Command};
use engine_core::types::{AccountId, Millis};

const MINUTE_MS: i64 = 60_000;
/// A quote prices for a second in these tests' markets, so a window is priced a second at a time.
const SECOND_MS: i64 = 1_000;
/// The node's tick interval.
const TICK_MS: i64 = 250;
/// The bound, and the holders of the three daily strikes of `friday_book` with its client, past the bound together by
/// enough for a second `Tick`.
const MAX: usize = MAX_BINARY_PAYOUTS_PER_COMMAND;
const LOW: usize = MAX / 2;
const BELOW: usize = MAX / 4;
const ABOVE: usize = MAX / 2 + 500;
/// The written holders that also hold an ETH strike in the two-underlying book, and its holders in debt: one that holds
/// `low`, which the first tick pays, and no in `above` past the bound's cut, which the second does; and one that holds
/// no in `above` alone, before the cut.
const ETH_HOLDERS: usize = 1_000;
const DEBTOR: u64 = 20_000;
const EARLY_DEBTOR: u64 = 100;

#[test]
fn before_v109_a_price_at_the_expiry_settles_it_whole_and_from_v109_only_a_tick_does() {
    for version in [ProtocolVersion::V107, ProtocolVersion::LATEST] {
        let (mut h, client) = launched_at(version, params());
        set_level(&mut h, LEVEL);
        let (below, above) = straddling(&h);
        let expiry = expiry_of(&h, below);
        buy(&mut h, &client, below, "10");
        sell(&mut h, &client, above, "10");
        let by_price = settled(&priced_through(&mut h, expiry, "100000"));
        let listed = |h: &Harness| [below, above].map(|id| h.engine.markets().contains_key(&id));
        if version < ProtocolVersion::V109 {
            let whole = |id| by_price.iter().any(|s| s.market == id && s.holders == 1 && s.remaining == 0);
            assert!(whole(below) && whole(above), "{version:?}: {by_price:?}");
            assert_eq!(listed(&h), [false, false], "{version:?}");
            continue;
        }
        assert!(by_price.is_empty(), "a price settles nothing: {by_price:?}");
        assert_eq!(listed(&h), [true, true]);
        let by_tick = settled(&h.cmd(Command::Tick));
        let whole = |id| by_tick.iter().any(|s| s.market == id && s.holders == 1 && s.remaining == 0);
        assert!(whole(below) && whole(above), "{by_tick:?}");
        assert_eq!(listed(&h), [false, false]);
    }
}

#[test]
fn before_v109_the_first_command_at_the_expiry_pays_more_holders_than_the_bound_whole() {
    let book = friday_book_at(ProtocolVersion::V107);
    let (mut h, friday) = (book.h, book.friday);
    let held: usize = still_listed(&h, friday).iter().map(|id| h.engine.markets()[id].binary_holders.len()).sum();
    assert!(held > MAX, "{held} holders");
    let events = priced_through(&mut h, friday, "100000");
    let rows = h.engine.take_derived().binary_payouts;
    assert_eq!(rows.len(), held, "the price at the expiry pays every holder");
    let parts = settled(&events);
    assert!(!parts.is_empty() && parts.iter().all(|part| part.remaining == 0), "{parts:?}");
    roots_cover(&parts, &rows);
    assert!(still_listed(&h, friday).is_empty(), "every strike of the expiry left");
}

#[test]
fn a_tick_pays_at_most_the_bound_in_order_and_the_next_goes_on_from_the_first_left_with_a_price_between() {
    let book = friday_book();
    let (mut h, friday, [low, below, above, _]) = (book.h, book.friday, book.strikes);
    assert!(h.engine.accounts().values().all(|a| a.positions.is_empty()), "no CFD position moves the NAV");
    assert!(settled(&priced_through(&mut h, friday, "100000")).is_empty());
    let total = cash(&h);
    let holders = |id: MarketId| -> Vec<AccountId> { h.engine.markets()[&id].binary_holders.iter().copied().collect() };
    let (low_holders, below_holders, above_holders) = (holders(low), holders(below), holders(above));
    assert_eq!((low_holders.len(), below_holders.len(), above_holders.len()), (LOW, BELOW, ABOVE));
    let (daily, weekly) = (due(&h, friday, ExpiryKind::Daily), due(&h, friday, ExpiryKind::Weekly));

    // The first tick: the daily's strikes by id, `low` and `below` whole and `above` cut at the bound, nothing of the
    // weekly.
    h.advance_to(friday + TICK_MS);
    let (first, rows) = tick(&mut h);
    assert_eq!(rows.len(), MAX, "the bound's payouts");
    let reached: Vec<MarketId> = daily.iter().copied().filter(|id| *id <= above).collect();
    assert_eq!(first.iter().map(|s| s.market).collect::<Vec<_>>(), reached);
    let counts = |events: &[BinarySettled], id| (part(events, id).holders, part(events, id).remaining);
    let cut = MAX - LOW - BELOW;
    assert_eq!(
        [counts(&first, low), counts(&first, below), counts(&first, above)],
        [(LOW as u64, 0), (BELOW as u64, 0), (cut as u64, (ABOVE - cut) as u64)]
    );
    let order: Vec<(MarketId, AccountId)> = rows.iter().map(|row| (row.market, row.account)).collect();
    let expected: Vec<(MarketId, AccountId)> = low_holders
        .iter()
        .map(|a| (low, *a))
        .chain(below_holders.iter().map(|a| (below, *a)))
        .chain(above_holders.iter().take(cut).map(|a| (above, *a)))
        .collect();
    assert!(order == expected, "by strike, then by account");
    roots_cover(&first, &rows);

    // What it leaves: `above` listed, its book holding the yes and no contracts left and their premiums, every strike
    // due marked at what it pays, and an unpaid holder's no valued at its payout by the exit, with no quote to sell
    // it at.
    assert!(![low, below].iter().any(|id| h.engine.markets().contains_key(id)));
    assert_eq!(h.engine.markets()[&above].binary_holders.len(), ABOVE - cut);
    for id in still_listed(&h, friday) {
        assert_book(&h, id);
    }
    let settling = marks(&h, friday);
    for (id, (strike, mark)) in &settling {
        let pays = if *strike <= f("100000") { Fixed::from_int(1) } else { Fixed::ZERO };
        assert_eq!(*mark, Some(pays), "strike {strike} of {id}");
    }
    let unpaid = *h.engine.markets()[&above]
        .binary_holders
        .iter()
        .find(|a| h.engine.accounts()[*a].binaries[&above].qty.is_negative())
        .expect("a no holder left");
    h.engine.state_root();
    let proof = h.engine.account_proof(unpaid).expect("a proof");
    let account = &h.engine.accounts()[&unpaid];
    assert_eq!(proof.equity(), Some(account.balance - account.binaries[&above].qty));
    assert!(h.engine.binary_quote(above).is_err(), "a settling strike has no quote");
    let nav = h.engine.house_nav();

    // A price between the ticks settles nothing and moves no settling strike's mark.
    h.advance_to(friday + 2 * TICK_MS);
    assert!(settled(&h.price(BTC, "101000")).is_empty());
    assert_eq!(marks(&h, friday), settling);
    assert_eq!(h.engine.house_nav(), nav);

    // The second tick pays the rest: `above`'s holders left, then the daily's other strikes, then the weekly's. A no
    // contract over the average pays 1 and a yes nothing.
    h.advance_to(friday + 3 * TICK_MS);
    let (second, rest) = tick(&mut h);
    assert_eq!(counts(&second, above), ((ABOVE - cut) as u64, 0));
    let markets: Vec<MarketId> = second.iter().map(|s| s.market).collect();
    let after: Vec<MarketId> = daily.iter().copied().filter(|id| *id >= above).chain(weekly).collect();
    assert_eq!(markets, after, "the daily's strikes left, then the weekly's");
    let paid_above: Vec<&BinaryPayoutRow> = rows.iter().chain(&rest).filter(|row| row.market == above).collect();
    assert!(paid_above.iter().map(|row| row.account).eq(above_holders.iter().copied()), "each holder once, in order");
    let pays = |row: &&BinaryPayoutRow| row.payout == if row.qty.is_negative() { -row.qty } else { Fixed::ZERO };
    assert!(paid_above.iter().all(pays), "no pays over the average and yes does not");
    roots_cover(&second, &rest);
    assert!(still_listed(&h, friday).is_empty(), "every strike of the expiry left");
    assert_eq!(h.engine.house_nav(), nav, "the NAV is the same whichever command paid");
    assert_eq!(cash(&h), total, "the payouts moved cash from the house to the holders");
    assert!(h.engine.accounts().values().all(|a| a.binaries.is_empty()));
    h.advance_to(friday + 4 * TICK_MS);
    assert!(settled(&h.cmd(Command::Tick)).is_empty(), "nothing is left to settle");
}

#[test]
fn a_part_paid_strike_at_exactly_the_average_is_marked_at_one_and_pays_its_yes_holders() {
    let book = friday_book();
    let (mut h, friday, [_, _, above, _]) = (book.h, book.friday, book.strikes);
    let strike = h.engine.markets()[&above].spec.binary.as_ref().unwrap().strike;
    // The window at `above`'s strike: its average is the strike, at which yes wins.
    priced_through(&mut h, friday, &strike.to_string());
    h.advance_to(friday + TICK_MS);
    let (first, _) = tick(&mut h);
    assert!(part_paid(&first, above), "{first:?}");
    assert!(part(&first, above).yes && part(&first, above).average == Some(strike));
    assert_eq!(h.engine.markets()[&above].mark, Some(Fixed::from_int(1)), "marked at what yes pays");
    h.advance_to(friday + 2 * TICK_MS);
    let (_, rest) = tick(&mut h);
    let wins = |row: &BinaryPayoutRow| row.payout == if row.qty.is_positive() { row.qty } else { Fixed::ZERO };
    assert!(rest.iter().filter(|row| row.market == above).all(wins), "yes pays at the average and no does not");
}

#[test]
fn every_holder_of_one_underlying_is_paid_before_the_next_and_a_debt_is_written_off_at_its_last_payout() {
    let book = build_friday_book(ProtocolVersion::LATEST, true);
    let (mut h, friday, [low, _, above, weekly]) = (book.h, book.friday, book.strikes);
    let (debtor, early) =
        (AccountId(common::binaries::holder(DEBTOR)), AccountId(common::binaries::holder(EARLY_DEBTOR)));
    let held = |h: &Harness, account, id| h.engine.accounts()[&account].binaries.get(&id).map(|holding| holding.qty);
    assert_eq!((held(&h, debtor, low), held(&h, debtor, above).map(Fixed::is_negative)), (Some(f("10")), Some(true)));
    assert_eq!(h.engine.accounts()[&early].binaries.len(), 1, "the early debtor holds `above` alone");
    let eth: BTreeSet<MarketId> = ladder(&h, ExpiryKind::Daily)
        .into_iter()
        .filter(|id| h.engine.markets()[id].spec.binary.as_ref().unwrap().underlying == ETH)
        .collect();
    assert!(eth.iter().any(|id| !h.engine.markets()[id].binary_holders.is_empty()), "ETH strikes are held");
    priced_through(&mut h, friday, "100000");
    let debt = h.engine.accounts()[&debtor].balance;
    assert!(debt.is_negative() && h.engine.accounts()[&early].balance == debt);

    // The first tick pays BTC alone. It pays the early debtor's `above` among the holders before the bound's cut and
    // writes off the rest of its debt, though `above` keeps holders; it pays the debtor's `low`, and the debtor still
    // holds `above`, so its debt stands.
    h.advance_to(friday + TICK_MS);
    let events = h.cmd(Command::Tick);
    let first = h.engine.take_derived().binary_payouts;
    assert!(first.iter().all(|row| !eth.contains(&row.market)), "no ETH holder before every BTC holder");
    assert!(first.iter().any(|row| row.account == debtor && row.market == low));
    let bad_debt = |events: &[Event], debtor| {
        events.iter().find_map(|e| match e {
            Event::BadDebt { account, amount } if *account == debtor => Some(*amount),
            _ => None,
        })
    };
    assert!(part_paid(&settled(&events), above));
    assert_eq!(bad_debt(&events, early), Some(-(debt + f("10"))), "at its last payout, its strike part paid");
    assert_eq!(bad_debt(&events, debtor), None, "a debt waits for the account's last payout");
    assert!(held(&h, debtor, above).is_some());

    // The second tick pays the rest of BTC, the weekly included, then ETH; the debtor's `above` pays and what is left
    // of its debt is written off.
    h.advance_to(friday + 2 * TICK_MS);
    let events = h.cmd(Command::Tick);
    let second = h.engine.take_derived().binary_payouts;
    let first_eth = second.iter().position(|row| eth.contains(&row.market)).expect("ETH is paid");
    let last_btc = second.iter().rposition(|row| !eth.contains(&row.market)).expect("BTC is paid");
    assert!(last_btc < first_eth, "every BTC holder, the weekly's included, before any ETH holder");
    assert!(second[..first_eth].iter().any(|row| row.market == weekly));
    let paid: Fixed = first.iter().chain(&second).filter(|row| row.account == debtor).map(|row| row.payout).sum();
    assert_eq!(paid, f("20"), "the debtor's yes in `low` and no in `above` both win");
    assert_eq!(bad_debt(&events, debtor), Some(-(debt + f("20"))), "the debt net of both payouts");
    assert_eq!(h.engine.accounts()[&debtor].balance, Fixed::ZERO);
}

#[test]
fn a_void_expiry_refunds_across_ticks_and_its_strikes_keep_their_marks() {
    let book = friday_book();
    let (mut h, friday, [_, _, above, _]) = (book.h, book.friday, book.strikes);
    let total = cash(&h);
    let one = Fixed::from_int(1);
    let held: Vec<(AccountId, Fixed)> = h.engine.markets()[&above]
        .binary_holders
        .iter()
        .map(|a| {
            let holding = h.engine.accounts()[a].binaries[&above];
            let per = if holding.qty.is_negative() { one - holding.entry } else { holding.entry };
            (*a, holding.qty.abs().mul(per))
        })
        .collect();
    let before = marks(&h, friday);
    // No price through the window: the index is missing, and every strike is void.
    h.advance_to(friday + TICK_MS);
    let (first, rows) = tick(&mut h);
    assert_eq!(rows.len(), MAX);
    assert!(first.iter().all(|s| s.void && !s.yes), "{first:?}");
    assert!(part_paid(&first, above), "{first:?}");
    assert_book(&h, above);
    let still: BTreeMap<_, _> = before.iter().filter(|(id, _)| h.engine.markets().contains_key(id)).collect();
    assert_eq!(marks(&h, friday).iter().collect::<BTreeMap<_, _>>(), still, "a void strike keeps its mark");
    h.advance_to(friday + 2 * TICK_MS);
    let (_, rest) = tick(&mut h);
    let refunds: Vec<(AccountId, Fixed)> =
        rows.iter().chain(&rest).filter(|row| row.market == above).map(|row| (row.account, row.payout)).collect();
    assert!(refunds == held, "each holder of yes or no is refunded what it paid, once");
    assert!(still_listed(&h, friday).is_empty());
    assert_eq!(cash(&h), total);
}

#[test]
fn a_state_restored_between_two_ticks_settles_the_rest_as_the_live_engine_does() {
    let book = friday_book();
    let (mut h, friday, [_, _, above, _]) = (book.h, book.friday, book.strikes);
    priced_through(&mut h, friday, "100000");
    h.advance_to(friday + TICK_MS);
    let (first, _) = tick(&mut h);
    assert!(part_paid(&first, above), "{first:?}");
    // The state between the ticks, encoded and decoded as a snapshot is, its holder and order indexes rebuilt from the
    // accounts rather than read.
    let mut restored: engine_core::Engine = serde_json::from_value(serde_json::to_value(&h.engine).unwrap()).unwrap();
    restored.rebuild_resting();
    restored.restore_indexes();
    assert_eq!(restored.state_root(), h.engine.state_root());
    h.advance_to(friday + 2 * TICK_MS);
    let next = engine_core::command::Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: Command::Tick };
    let restored_events = restored.apply(&next).expect("in sequence");
    let restored_rows = restored.take_derived().binary_payouts;
    let live_events = h.cmd(Command::Tick);
    let live_rows = h.engine.take_derived().binary_payouts;
    assert!(
        restored_events == live_events && restored_rows == live_rows,
        "the restored engine settles as the live one"
    );
    assert_eq!(restored.state_root(), h.engine.state_root());
    assert!(settled(&live_events).iter().any(|s| s.market == above && s.remaining == 0));
}

// ── Helpers ──

/// A book whose daily and weekly expire together on Friday 2026-10-30 at 08:00: client 1 holding yes in the daily
/// strikes `low` and `below` under the index, no in `above` over it and yes in a weekly strike under it, and holders
/// written in, `LOW`, `BELOW` and `ABOVE` of the three daily strikes with the client, the first two holding yes and
/// those of `above` no and yes in turn, past the bound together.
struct FridayBook {
    h: Harness,
    friday: Millis,
    strikes: [MarketId; 4],
}

fn friday_book() -> FridayBook {
    friday_book_at(ProtocolVersion::LATEST)
}

/// `friday_book` at `version`.
fn friday_book_at(version: ProtocolVersion) -> FridayBook {
    build_friday_book(version, false)
}

/// `friday_book` at `version`, and with `eth` ETH's ladders listed too, the first `ETH_HOLDERS` written holders also
/// holding an ETH daily strike, and the written holders `DEBTOR` and `EARLY_DEBTOR` in debt.
fn build_friday_book(version: ProtocolVersion, eth: bool) -> FridayBook {
    let (mut h, client) = launched_at(version, params());
    h.advance_to(Utc.with_ymd_and_hms(2026, 10, 29, 7, 30, 0).unwrap().timestamp_millis());
    h.price(BTC, "100000");
    set_level(&mut h, LEVEL);
    if eth {
        h.price(ETH, "3000");
        h.operate(AdminCommand::SetBinaryVol(VolChange { underlying: ETH, level_bps: LEVEL }));
    }
    let friday = Utc.with_ymd_and_hms(2026, 10, 30, 8, 0, 0).unwrap().timestamp_millis();
    let (below, above) = straddling(&h);
    assert_eq!(expiry_of(&h, below), friday);
    let daily = due(&h, friday, ExpiryKind::Daily);
    let low = daily[daily.iter().position(|id| *id == below).expect("listed") - 1];
    let weekly = due(&h, friday, ExpiryKind::Weekly)
        .into_iter()
        .rfind(|id| h.engine.markets()[id].spec.binary.as_ref().unwrap().strike < f("100000"))
        .expect("a weekly strike under the index");
    for market in [low, below, weekly] {
        buy(&mut h, &client, market, "10");
    }
    sell(&mut h, &client, above, "10");
    let holding = |id| h.engine.accounts()[&client.account].binaries[&id];
    let (in_low, in_below, in_above) = (holding(low), holding(below), holding(above));
    let eth_strike = eth.then(|| {
        let ids: Vec<MarketId> = ladder(&h, ExpiryKind::Daily)
            .into_iter()
            .filter(|id| h.engine.markets()[id].spec.binary.as_ref().unwrap().underlying == ETH)
            .collect();
        ids[ids.len() / 2]
    });
    let holdings = |n: u64| {
        if eth && n == EARLY_DEBTOR {
            return vec![(above, in_above)];
        }
        let n = n as usize;
        let mut held = vec![(above, if n.is_multiple_of(2) { in_above } else { in_below })];
        if n < LOW - 1 {
            held.push((low, in_low));
        }
        if n < BELOW - 1 {
            held.push((below, in_below));
        }
        if let Some(strike) = eth_strike.filter(|_| n < ETH_HOLDERS) {
            held.push((strike, in_below));
        }
        held
    };
    let balance = |n| if eth && [DEBTOR, EARLY_DEBTOR].contains(&n) { f("-50") } else { Fixed::from_int(1_000) };
    write_holders_with(&mut h, client.account, (ABOVE - 1) as u64, holdings, balance);
    FridayBook { h, friday, strikes: [low, below, above, weekly] }
}

/// Prices BTC at `price` each second through the half hour before `expiry_ms`, the last at the expiry itself: the
/// events.
fn priced_through(h: &mut Harness, expiry_ms: Millis, price: &str) -> Vec<Event> {
    h.advance_to(expiry_ms - 31 * MINUTE_MS);
    let mut events = h.price(BTC, price);
    while h.ts < expiry_ms {
        h.advance_to((h.ts + SECOND_MS).min(expiry_ms));
        events.extend(h.price(BTC, price));
    }
    events
}

/// A `Tick`: the strikes it settled and the payout rows it derived.
fn tick(h: &mut Harness) -> (Vec<BinarySettled>, Vec<BinaryPayoutRow>) {
    let events = h.cmd(Command::Tick);
    (settled(&events), h.engine.take_derived().binary_payouts)
}

/// The strikes `events` settled, in order.
fn settled(events: &[Event]) -> Vec<BinarySettled> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::BinarySettled(settled) => Some(settled.clone()),
            _ => None,
        })
        .collect()
}

/// Checks that `parts`, one command's settlements, cover `rows`, its derived rows, in turn: each its own holders' rows,
/// their sum and their root.
fn roots_cover(parts: &[BinarySettled], rows: &[BinaryPayoutRow]) {
    let mut rest = rows;
    for part in parts {
        let (own, after) = rest.split_at(usize::try_from(part.holders).expect("a count"));
        rest = after;
        assert!(own.iter().all(|row| row.market == part.market), "{part:?}");
        assert_eq!(PayoutsTree::new(own).root(), part.payouts_root, "{part:?}");
        assert_eq!(own.iter().map(|row| row.payout).sum::<Fixed>(), part.paid, "{part:?}");
    }
    assert!(rest.is_empty(), "every row is under a settlement");
}

/// BTC's binary markets of `kind` expiring at `expiry_ms`, by id.
fn due(h: &Harness, expiry_ms: Millis, kind: ExpiryKind) -> Vec<MarketId> {
    let btc = |id: &MarketId| h.engine.markets()[id].spec.binary.as_ref().unwrap().underlying == BTC;
    let set: BTreeSet<MarketId> =
        ladder(h, kind).into_iter().filter(|id| btc(id) && expiry_of(h, *id) == expiry_ms).collect();
    set.into_iter().collect()
}

/// Each listed strike expiring at `expiry_ms`, by id, with its strike and its mark.
fn marks(h: &Harness, expiry_ms: Millis) -> BTreeMap<MarketId, (Fixed, Option<Fixed>)> {
    h.engine
        .markets()
        .values()
        .filter_map(|m| {
            m.spec.binary.as_ref().filter(|b| b.expiry_ms == expiry_ms).map(|b| (m.spec.id, (b.strike, m.mark)))
        })
        .collect()
}

/// `market`'s settlement among `parts`, one command's settlements.
fn part(parts: &[BinarySettled], market: MarketId) -> BinarySettled {
    parts.iter().find(|part| part.market == market).cloned().expect("settled")
}

/// Whether `parts`, one command's settlements, paid part of `market` and left some of its holders.
fn part_paid(parts: &[BinarySettled], market: MarketId) -> bool {
    parts.iter().any(|part| part.market == market && part.holders > 0 && part.remaining > 0)
}

/// Checks that `market`'s book, its clients' quantity and cost and each side's premiums, is the holdings left: yes
/// contracts less no, the no contracts negated, and what each side's holders paid for them.
fn assert_book(h: &Harness, market: MarketId) {
    let state = &h.engine.markets()[&market];
    let one = Fixed::from_int(1);
    let [mut yes, mut no, mut yes_paid, mut no_paid] = [Fixed::ZERO; 4];
    for account in &state.binary_holders {
        let holding = h.engine.accounts()[account].binaries[&market];
        if holding.qty.is_positive() {
            yes += holding.qty;
            yes_paid += holding.qty.mul(holding.entry);
        } else {
            no -= holding.qty;
            no_paid += (-holding.qty).mul(one - holding.entry);
        }
    }
    let book = (state.client_qty, state.client_cost, state.binary_yes_paid, state.binary_no_paid);
    assert_eq!(book, (yes - no, -no, yes_paid, no_paid), "market {market}");
}

/// The strikes expiring at `expiry_ms` still listed.
fn still_listed(h: &Harness, expiry_ms: Millis) -> Vec<MarketId> {
    marks(h, expiry_ms).into_keys().collect()
}

/// The cash of every account and the house.
fn cash(h: &Harness) -> Fixed {
    h.engine.accounts().values().map(|a| a.balance).sum::<Fixed>() + h.engine.house_cash()
}
