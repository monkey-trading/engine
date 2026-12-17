//! What a pre-open window takes: a market order waits on a resting-order slot and a cancel or cancel-all takes it off
//! the book, a close-all, which closes now, refuses the market, a guaranteed stop is refused on a waiting order and
//! the reopening fills one the price passes at its level, and a split at the open scales a waiting order.

use engine_core::command::{AdminCommand, OrderKind};
use engine_core::corporate::{Adjustment, CorporateAction};
use engine_core::event::{CancelReason, Event, Reject};
use engine_core::operator_bounds::{NOTICE_MS, ParamsNotice};
use engine_core::params::ProtocolParams;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;

use crate::common::batch::{cancel_all, close_all, closes};
use crate::common::close_spread::{reduce, rest, trade};
use crate::common::events::{fills, only_fill, rejection};
use crate::common::guaranteed::{SPEC_V102, TOTAL_CAP_BPS, funded_at};
use crate::common::levels::{guaranteed, levels, open_with, order_with};
use crate::common::pre_open::{
    ROLLBACK_MS, accepted, genesis, genesis_from, market_kind, reopened_at, resume, rollback, tuesday, windows,
};
use crate::common::toxicity::v54_params;
use crate::common::weekend::{OIL, client};
use crate::common::{AAPL, BTC, Client, f, ny};

#[test]
fn a_waiting_market_order_uses_a_resting_order_slot() {
    let (mut h, a, _) = genesis_from(ProtocolParams { max_resting_orders: 2, ..v54_params() });
    h.advance_to(tuesday(10, 0));
    h.price(OIL, "70");
    accepted(&rest(&mut h, &a, OIL, Side::Buy, "100", OrderKind::Limit { price: f("65") }));
    h.advance_to(tuesday(16, 56));
    let waiting = trade(&mut h, &a, OIL, Side::Buy, "100", "70");
    assert_eq!(accepted(&waiting).len(), 1, "{waiting:?}");
    assert_eq!(rejection(&trade(&mut h, &a, OIL, Side::Buy, "100", "70")), &Reject::TooManyOrders { max: 2 });
    // A reduce-only order uses one too, as it rests until the reopening.
    assert_eq!(rejection(&reduce(&mut h, &a, OIL, Side::Sell, "100", "70")), &Reject::TooManyOrders { max: 2 });
}

#[test]
fn a_cancel_all_in_the_window_takes_waiting_orders_off_the_book() {
    let (mut h, a, _) = genesis_from(v54_params());
    h.advance_to(tuesday(10, 0));
    h.price(OIL, "70");
    h.advance_to(tuesday(16, 57));
    let waiting = accepted(&trade(&mut h, &a, OIL, Side::Buy, "100", "70"))[0];
    let signer = Client { expires_at: h.ts + 60_000, ..Client::new(1) };
    let events = h.cmd(cancel_all(&signer, a.account, h.engine.next_request_nonce(a.account)));
    let cancelled = Event::OrderCancelled { account: a.account, order_id: waiting, reason: CancelReason::Client };
    assert!(events.contains(&cancelled), "{events:?}");
    h.advance_to(tuesday(17, 0));
    let events = h.price(OIL, "68");
    assert_eq!(reopened_at(&events, OIL), Some(f("68")));
    assert!(fills(&events).is_empty(), "{events:?}");
}

#[test]
fn a_close_all_refuses_a_market_in_its_window_and_a_reduce_only_order_waits() {
    let (mut h, a, _) = genesis_from(v54_params());
    h.advance_to(tuesday(10, 0));
    h.price(OIL, "70");
    only_fill(&trade(&mut h, &a, OIL, Side::Buy, "100", "70"));
    h.advance_to(tuesday(16, 57));
    let signer = Client { expires_at: h.ts + 60_000, ..Client::new(1) };
    let nonce = h.engine.next_request_nonce(a.account);
    let events = h.cmd(close_all(&h, &signer, a.account, nonce, closes(&[OIL], "70"), None));
    assert_eq!(rejection(&events), &Reject::MarketClosed, "a close-all closes now: {events:?}");
    let close = accepted(&reduce(&mut h, &a, OIL, Side::Sell, "100", "70"))[0];
    h.advance_to(tuesday(17, 0));
    assert_eq!(only_fill(&h.price(OIL, "68")).order_id, close);
    assert!(h.engine.accounts()[&a.account].positions.is_empty());
}

#[test]
fn a_guaranteed_stop_is_refused_on_a_waiting_order_and_one_the_reopening_passes_fills_at_its_level() {
    let (mut h, a, _) = funded_at(ProtocolVersion::LATEST, SPEC_V102, TOTAL_CAP_BPS);
    // The windows, by notice as after launch.
    let due = h.ts + NOTICE_MS;
    let notice = ParamsNotice { pre_open: Some(windows()), effective_at: due, ..ParamsNotice::default() };
    assert_eq!(h.operate(AdminCommand::AnnounceParams(notice)).last(), Some(&Event::AdminApplied));
    h.advance_to(due);
    let params = ProtocolParams { pre_open: Some(windows()), ..h.engine.params().unwrap().clone() };
    assert_eq!(h.operate(AdminCommand::SetParams(params)).last(), Some(&Event::AdminApplied));
    h.price(BTC, "100000");
    only_fill(&open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", guaranteed("95000")));
    let checkpoint = h.log.len() as u64 - 1;
    let now = h.ts;
    resume(&mut h, rollback(checkpoint, now, now));
    let end = now + ROLLBACK_MS;
    // A market order naming a guaranteed stop is refused while BTC cannot trade.
    let events = order_with(&mut h, &a, BTC, Side::Buy, "0.1", market_kind("100000"), false, guaranteed("95000"));
    assert!(matches!(rejection(&events), Reject::GuaranteedStopUnavailable { .. }), "{events:?}");
    // BTC reopens at 90,000, through A's stop: it fills at its level, 95,000.
    h.advance_to(end);
    let events = h.price(BTC, "90000");
    assert_eq!(reopened_at(&events, BTC), Some(f("90000")));
    let fill = only_fill(&events);
    assert_eq!((fill.account, fill.index, fill.price), (a.account, f("90000"), f("95000")), "{events:?}");
}

#[test]
fn a_split_at_the_open_scales_an_order_waiting_for_the_reopening() {
    let (mut h, a, _) = genesis();
    h.price(AAPL, "200");
    // A 4-for-1 split around Wednesday 28 October's close, ex at Thursday's 09:30 open, with a week's notice.
    let split = CorporateAction {
        id: "split".into(),
        market: AAPL,
        previous_close: ny(2026, 10, 28, 16, 0),
        ex_open: ny(2026, 10, 29, 9, 30),
        adjustment: Adjustment::Split { new_units: 4, old_units: 1 },
    };
    let events = h.operate(AdminCommand::ScheduleCorporateAction(split));
    assert!(events.contains(&Event::AdminApplied), "{events:?}");
    h.advance_to(ny(2026, 10, 29, 9, 26));
    h.cmd(engine_core::command::Command::Tick);
    let waiting = accepted(&trade(&mut h, &a, AAPL, Side::Buy, "10", "200"))[0];
    // At the open the split scales the waiting order to 40 shares, and the first price in the new units fills it.
    h.advance_to(ny(2026, 10, 29, 9, 30));
    let events = h.price(AAPL, "50");
    assert_eq!(reopened_at(&events, AAPL), Some(f("50")), "{events:?}");
    let fill = only_fill(&events);
    assert_eq!((fill.order_id, fill.qty, fill.index), (waiting, f("40"), f("50")), "{events:?}");
}

#[test]
fn a_waiting_market_order_naming_levels_fills_with_them_on_the_slot_it_held() {
    // Two slots: A's resting limit takes one, its waiting market order the other.
    let (mut h, a, b) = genesis_from(ProtocolParams { max_resting_orders: 2, ..v54_params() });
    h.advance_to(tuesday(10, 0));
    h.price(OIL, "70");
    accepted(&rest(&mut h, &a, OIL, Side::Buy, "100", OrderKind::Limit { price: f("60") }));
    h.advance_to(tuesday(16, 56));
    let named = levels(Some("75"), Some("65"));
    let waiting = order_with(&mut h, &a, OIL, Side::Buy, "100", market_kind("70"), false, named);
    let waiting = accepted(&waiting)[0];
    // A stop loss on the wrong side of the reopening price refuses a second order's fill, which is cancelled.
    let wrong = order_with(&mut h, &b, OIL, Side::Buy, "100", market_kind("70"), false, levels(None, Some("68.5")));
    let wrong = accepted(&wrong)[0];
    h.advance_to(tuesday(17, 0));
    let events = h.price(OIL, "68");
    assert_eq!(only_fill(&events).order_id, waiting, "{events:?}");
    let held = h.engine.accounts()[&a.account].levels[&OIL];
    assert_eq!((held.take_profit, held.stop_loss), (Some(f("75")), Some(f("65"))));
    let cancelled = Event::OrderCancelled { account: b.account, order_id: wrong, reason: CancelReason::Unfillable };
    assert!(events.contains(&cancelled), "{events:?}");
}

#[test]
fn a_waiting_reversal_its_ceiling_refuses_closes_the_position_and_cancels_the_rest() {
    // Level 1 quadruples oil's 8bp top band to 32bp, past its 25bp close-spread ceiling.
    let mut params = v54_params();
    params.stress_levels[1].size_spread_multiplier_bps = 40_000;
    let (mut h, _, _) = genesis_from(params);
    let a = client(&mut h, 3, "10000000");
    h.advance_to(tuesday(10, 0));
    h.price(OIL, "70");
    only_fill(&trade(&mut h, &a, OIL, Side::Buy, "1000", "70"));
    let (checkpoint, now) = (h.log.len() as u64 - 1, h.ts);
    resume(&mut h, rollback(checkpoint, now - 1_000, now));
    let floor = h.operate(AdminCommand::SetStressFloor { market: Some(OIL), level: 1 });
    assert!(floor.contains(&Event::AdminApplied), "{floor:?}");
    // A sell of 601,000 waits: it closes the 1,000 and opens $42M short, whose blended spread is over the ceiling.
    let [waiting] = accepted(&trade(&mut h, &a, OIL, Side::Sell, "601000", "70"))[..] else { panic!("one order") };
    // At the reopening the reversal is refused, so its closing slice closes the long and the rest is cancelled.
    h.advance_to(now + ROLLBACK_MS);
    let events = h.price(OIL, "70");
    let fill = only_fill(&events);
    assert_eq!((fill.order_id, fill.qty, fill.position), (waiting, f("1000"), f("0")), "{events:?}");
    let cancelled = Event::OrderCancelled { account: a.account, order_id: waiting, reason: CancelReason::Unfillable };
    assert!(events.contains(&cancelled), "{events:?}");
}
