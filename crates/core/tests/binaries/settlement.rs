//! Settlement: the window's average, each strike paid or voided, its holders' payouts derived under the root it logs,
//! and the markets taken out of the state.

use super::trading::{balance, buy, f, held, market_ready, refusal, sell};
use super::*;
use engine_core::binary::{BinaryPayoutRow, BinarySettled, PayoutsTree};
use engine_core::command::Command;
use engine_core::eip712::B256;
use engine_core::pre_open::{PreOpenWindows, Rollback};

const MINUTE_MS: i64 = 60_000;
/// A quote prices for a second in these tests' markets, so a window is priced a second at a time.
const SECOND_MS: i64 = 1_000;

/// The expiry of the daily `market`.
pub fn expiry_of(h: &Harness, market: MarketId) -> i64 {
    h.engine.markets()[&market].spec.binary.as_ref().unwrap().expiry_ms
}

/// The dailies of the first expiry whose strike lies below, and above, the index.
pub fn straddling(h: &Harness) -> (MarketId, MarketId) {
    let spot = h.engine.markets()[&BTC].mark.unwrap();
    let first = h.engine.markets()[&ladder(h, ExpiryKind::Daily)[0]].spec.binary.as_ref().unwrap().expiry_ms;
    let strikes: Vec<(Fixed, MarketId)> = ladder(h, ExpiryKind::Daily)
        .into_iter()
        .map(|id| (h.engine.markets()[&id].spec.binary.as_ref().unwrap().strike, id))
        .filter(|(_, id)| expiry_of(h, *id) == first)
        .collect();
    let below = strikes.iter().rev().find(|(strike, _)| *strike < spot).unwrap().1;
    let above = strikes.iter().find(|(strike, _)| *strike > spot).unwrap().1;
    (below, above)
}

/// Prices BTC at `price` every second from half an hour before `expiry_ms` to it, then settles with a tick at it: the
/// events, and the payout rows the commands derived.
pub fn through_the_window(h: &mut Harness, expiry_ms: i64, price: &str) -> (Vec<Event>, Vec<BinaryPayoutRow>) {
    h.advance_to(expiry_ms - 31 * MINUTE_MS);
    h.price(BTC, price);
    let (mut events, mut payouts) = (Vec::new(), Vec::new());
    while h.ts < expiry_ms {
        h.advance_to((h.ts + SECOND_MS).min(expiry_ms));
        events.extend(h.price(BTC, price));
        payouts.extend(h.engine.take_derived().binary_payouts);
    }
    events.extend(h.cmd(Command::Tick));
    payouts.extend(h.engine.take_derived().binary_payouts);
    (events, payouts)
}

fn payouts(rows: &[BinaryPayoutRow]) -> Vec<(MarketId, Fixed, Fixed)> {
    rows.iter().map(|row| (row.market, row.qty, row.payout)).collect()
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

#[test]
fn the_yes_side_of_a_strike_below_the_average_is_paid_and_the_no_side_of_one_above_it() {
    let (mut h, client, _) = market_ready();
    let (below, above) = straddling(&h);
    let expiry = expiry_of(&h, below);
    buy(&mut h, &client, below, "100");
    sell(&mut h, &client, above, "50");
    let cash = balance(&h, &client);
    let house = h.engine.house_cash();
    let (events, rows) = through_the_window(&mut h, expiry, "100000");
    let settled: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::BinarySettled(s) if s.market == below || s.market == above => {
                Some((s.market, s.yes, s.void, s.average))
            }
            _ => None,
        })
        .collect();
    assert_eq!(settled, [(below, true, false, Some(f("100000"))), (above, false, false, Some(f("100000")))]);
    // Yes at the lower strike pays 1 a contract; no at the upper strike pays 1 a contract.
    assert_eq!(payouts(&rows), [(below, f("100"), f("100")), (above, f("-50"), f("50"))]);
    assert!(!events.iter().any(|e| matches!(e, Event::BinaryPayout(_))), "no payout is logged: {events:?}");
    assert_eq!(balance(&h, &client), cash + f("150"));
    assert_eq!(h.engine.house_cash(), house - f("150"));
    assert_eq!(held(&h, &client, below), Fixed::ZERO);
    assert!(h.engine.accounts()[&client.account].binaries.is_empty());
    assert!(
        !h.engine.markets().contains_key(&below) && !h.engine.markets().contains_key(&above),
        "settled markets leave the state"
    );
    let _ = refusal;
}

#[test]
fn the_average_weights_each_price_by_the_time_it_held_and_a_strike_at_the_average_pays_yes() {
    let (mut h, client, _) = market_ready();
    let (below, above) = straddling(&h);
    let expiry = expiry_of(&h, below);
    // The strike at exactly the average of a half hour at 100000 and a half at 101000 pays its yes side: pick the
    // listed strike nearest 100500 and move the prices so that the average is it.
    let strike = h.engine.markets()[&below].spec.binary.as_ref().unwrap().strike;
    let target = strike;
    let (low, high) = (target - f("500"), target + f("500"));
    buy(&mut h, &client, below, "10");
    sell(&mut h, &client, above, "10");
    h.advance_to(expiry - 31 * MINUTE_MS);
    h.price(BTC, &low.to_string());
    let mut events = Vec::new();
    while h.ts < expiry {
        h.advance_to((h.ts + SECOND_MS).min(expiry));
        let price = if h.ts - (expiry - 30 * MINUTE_MS) < 15 * MINUTE_MS { low } else { high };
        events.extend(h.price(BTC, &price.to_string()));
    }
    events.extend(h.cmd(Command::Tick));
    let settled = events
        .iter()
        .find_map(|e| match e {
            Event::BinarySettled(s) if s.market == below => Some(s.clone()),
            _ => None,
        })
        .expect("the strike settled");
    assert_eq!((settled.average, settled.yes, settled.void), (Some(target), true, false), "{settled:?}");
    assert_eq!(held(&h, &client, below), Fixed::ZERO);
}

#[test]
fn an_index_missing_for_more_than_a_sixth_of_the_window_voids_every_strike_and_refunds_what_was_paid() {
    let (mut h, client, _) = market_ready();
    let (below, above) = straddling(&h);
    let expiry = expiry_of(&h, below);
    let before = balance(&h, &client);
    let house = h.engine.house_cash();
    buy(&mut h, &client, below, "100");
    sell(&mut h, &client, above, "100");
    // No price at all through the window: the quotes go stale and the index is missing.
    h.advance_to(expiry + 1);
    let events = h.cmd(Command::Tick);
    assert!(events.iter().any(|e| matches!(e, Event::BinarySettled(s) if s.market == below && s.void && !s.yes)));
    assert_eq!(balance(&h, &client), before, "what the account paid comes back whole");
    assert_eq!(h.engine.house_cash(), house);
    assert!(h.engine.accounts()[&client.account].binaries.is_empty());
    h.assert_conserved(Fixed::ZERO);
}

#[test]
fn an_index_missing_for_five_minutes_of_the_window_settles_and_for_a_second_more_voids() {
    for (missing_seconds, void) in [(300, false), (301, true)] {
        let (mut h, client, _) = market_ready();
        let (below, _) = straddling(&h);
        let expiry = expiry_of(&h, below);
        buy(&mut h, &client, below, "10");
        h.advance_to(expiry - 31 * MINUTE_MS);
        h.price(BTC, "100000");
        // A price each second but for a stretch in the window, whose last quote prices through its own second.
        let gap_start = expiry - 20 * MINUTE_MS;
        let mut events = Vec::new();
        while h.ts < expiry {
            h.advance_to((h.ts + SECOND_MS).min(expiry));
            let skipped = h.ts >= gap_start && h.ts < gap_start + missing_seconds * SECOND_MS;
            if !skipped {
                events.extend(h.price(BTC, "100000"));
            }
        }
        events.extend(h.cmd(Command::Tick));
        let voided = events.iter().any(|e| matches!(e, Event::BinarySettled(s) if s.market == below && s.void));
        assert_eq!(voided, void, "{missing_seconds} s missing: {events:?}");
    }
}

#[test]
fn a_rollback_window_over_a_settlement_window_counts_the_index_its_quotes_give() {
    let (mut h, client) = ready_with_windows();
    let (below, _) = straddling(&h);
    let expiry = expiry_of(&h, below);
    buy(&mut h, &client, below, "10");
    h.advance_to(expiry - 31 * MINUTE_MS);
    h.price(BTC, "100000");
    let (checkpoint_seq, from_ms) = (h.engine.last_seq().unwrap(), h.ts);
    // BTC is priced each second through the window, and the node resumes after a rollback twenty minutes before the
    // expiry: BTC is in its window to ten minutes past it, trading nothing, while its quotes still price its index.
    let mut events = Vec::new();
    while h.ts < expiry {
        h.advance_to((h.ts + SECOND_MS).min(expiry));
        if h.ts == expiry - 20 * MINUTE_MS {
            let rollback = Rollback { checkpoint_seq, checkpoint_root: B256::ZERO, from_ms, to_ms: from_ms };
            h.cmd(Command::ResumeAfterRollback(rollback));
            assert!(h.engine.markets()[&BTC].pre_open.is_some());
        }
        events.extend(h.price(BTC, "100000"));
    }
    events.extend(h.cmd(Command::Tick));
    let settled = events.iter().find_map(|e| match e {
        Event::BinarySettled(s) if s.market == below => Some((s.void, s.average)),
        _ => None,
    });
    assert_eq!(settled, Some((false, Some(f("100000")))), "{events:?}");
}

/// `market_ready`'s setup with its parameters naming the launch pre-open windows too: 30 minutes after a rollback
/// and 5 minutes ending at each open.
fn ready_with_windows() -> (Harness, Client) {
    let (mut h, client, _) = funded_at(ProtocolVersion::LATEST);
    let windows = PreOpenWindows { rollback_ms: 30 * MINUTE_MS, session_ms: 5 * MINUTE_MS };
    let at = h.ts + NOTICE_MS;
    let binaries = Some(Box::new(params()));
    h.operator_admin(AdminCommand::AnnounceParams(ParamsNotice {
        binaries,
        pre_open: Some(windows),
        effective_at: at,
        ..ParamsNotice::default()
    }));
    h.advance_to(at);
    let named = ProtocolParams {
        binaries: Some(params()).into(),
        pre_open: Some(windows),
        ..h.engine.params().unwrap().clone()
    };
    h.operator_admin(AdminCommand::SetParams(named));
    h.price(BTC, "100000");
    set_level(&mut h, LEVEL);
    (h, client)
}

#[test]
fn settlement_conserves_cash_and_leaves_no_holding_market_or_window_behind() {
    let (mut h, client, _) = market_ready();
    let (below, above) = straddling(&h);
    let expiry = expiry_of(&h, below);
    buy(&mut h, &client, below, "37");
    sell(&mut h, &client, above, "11");
    sell(&mut h, &client, below, "5");
    h.assert_conserved(Fixed::ZERO);
    let _ = through_the_window(&mut h, expiry, "100000");
    h.assert_conserved(Fixed::ZERO);
    assert!(
        h.engine.markets().values().all(|m| m.spec.binary.as_ref().is_none_or(|b| b.expiry_ms > expiry)),
        "every strike of the expiry left the state"
    );
    // The weekly of the same underlying is still listed, with its window.
    assert!(!ladder(&h, ExpiryKind::Weekly).is_empty());
}

#[test]
fn each_strike_logs_the_root_over_its_holders_payouts_and_their_sum_and_a_replay_derives_the_same_rows() {
    let (mut h, client, _) = market_ready();
    let (below, above) = straddling(&h);
    let expiry = expiry_of(&h, below);
    let others: Vec<Client> =
        (0x61..0x65).map(|seed| Client { expires_at: h.ts + 3_600_000, ..Client::new(seed) }).collect();
    for other in &others {
        common::close_spread::attest(&mut h, other);
        common::close_spread::fund(&mut h, other, "10000");
    }
    buy(&mut h, &client, below, "100");
    sell(&mut h, &client, above, "50");
    for (n, other) in others.iter().enumerate() {
        buy(&mut h, other, below, &(n + 1).to_string());
        sell(&mut h, other, above, &(2 * n + 3).to_string());
    }
    let (events, rows) = through_the_window(&mut h, expiry, "100000");
    let strikes = settled(&events);
    let mut rest = &rows[..];
    for strike in &strikes {
        let (own, after) = rest.split_at(usize::try_from(strike.holders).expect("a count"));
        rest = after;
        assert!(own.iter().all(|row| row.market == strike.market), "{strike:?}: {own:?}");
        assert!(own.windows(2).all(|pair| pair[0].account < pair[1].account), "in account order: {own:?}");
        assert_eq!(PayoutsTree::new(own).root(), strike.payouts_root, "{strike:?}");
        assert_eq!(own.iter().map(|row| row.payout).sum::<Fixed>(), strike.paid, "{strike:?}");
        let tree = PayoutsTree::new(own);
        assert!(own.iter().all(|row| tree.proof(own, row.account).is_some_and(|p| p.verify(strike.payouts_root))));
    }
    assert!(rest.is_empty(), "every row is under a strike");
    let paid: Vec<_> = strikes.iter().filter(|s| s.market == below || s.market == above).map(|s| s.holders).collect();
    assert_eq!(paid, [5, 5], "each holder of each strike is one row");
    let empty = strikes.iter().find(|s| s.holders == 0).expect("a strike nobody held");
    assert_eq!((empty.paid, empty.payouts_root), (Fixed::ZERO, engine_core::eip712::B256::ZERO));

    // Two replays of the log agree with each other and with the live engine at the command that settled: the tick.
    let settles_at = h
        .log
        .iter()
        .position(|sequenced| sequenced.ts >= expiry && sequenced.cmd == Command::Tick)
        .expect("the tick at the expiry");
    let replays: Vec<_> = (0..2)
        .map(|_| {
            let mut engine = engine_core::Engine::new();
            let (mut logged, mut derived) = (Vec::new(), Vec::new());
            for sequenced in &h.log[..=settles_at] {
                logged = engine.apply(sequenced).expect("the log replays");
                derived = engine.take_derived().binary_payouts;
            }
            (settled(&logged), derived)
        })
        .collect();
    assert_eq!(replays[0], replays[1], "two replays agree");
    assert_eq!(replays[0], (strikes, rows), "a replay derives the live rows");
}
