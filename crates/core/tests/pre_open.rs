//! `V112`'s pre-open window at a session's open, through `Engine::apply`: a market shut for its daily break enters
//! the window five minutes before it opens, takes orders in it and fills none, and at the open takes its first index
//! as its one reopening price, at which it fills the orders waiting and those the price triggers in their fixed
//! order before its close-outs run. The window after a rollback is in `pre_open/rollback.rs`, what the window
//! takes in `pre_open/orders.rs`, the weekend gap's close-out beside the windows in `pre_open/weekend.rs`, and the
//! windows' notice in `pre_open/bounds.rs`.

mod common;

#[path = "pre_open/bounds.rs"]
mod bounds;
#[path = "pre_open/levels.rs"]
mod levels;
#[path = "pre_open/orders.rs"]
mod orders;
#[path = "pre_open/preview.rs"]
mod preview;
#[path = "pre_open/rollback.rs"]
mod rollback;
#[path = "pre_open/weekend.rs"]
mod weekend;

use common::close_spread::{reduce, rest, trade};
use common::events::{fills, only_fill, rejection};
use common::f;
use common::levels::{levels, open_with, set};
use common::micro::replay_both_ways;
use common::pre_open::{accepted, genesis, genesis_naming, pre_open_until, reopened_at, tuesday};
use common::weekend::{OIL, client, genesis_with, globex, period};
use engine_core::command::{AdminCommand, Command, OrderKind};
use engine_core::event::{CancelReason, Event, Reject};
use engine_core::params::ProtocolParams;
use engine_core::pre_open::PreOpen;
use engine_core::protocol::ProtocolVersion;
use engine_core::session::Schedule;
use engine_core::types::Side;

#[test]
fn orders_in_the_window_before_an_open_wait_and_fill_at_the_reopening_price() {
    let (mut h, a, b) = genesis();
    h.advance_to(tuesday(10, 0));
    h.price(OIL, "70");
    only_fill(&trade(&mut h, &a, OIL, Side::Buy, "1000", "70"));
    // Shut for its daily break and more than five minutes from the open, oil takes no market order, as before.
    h.advance_to(tuesday(16, 30));
    assert_eq!(rejection(&trade(&mut h, &b, OIL, Side::Sell, "100", "70")), &Reject::MarketClosed);
    assert_eq!(h.engine.markets()[&OIL].pre_open, None);

    // Five minutes before the open it enters the window, which ends at the open.
    h.advance_to(tuesday(16, 55));
    let events = h.cmd(Command::Tick);
    assert_eq!(pre_open_until(&events, OIL), Some(tuesday(17, 0)), "{events:?}");
    let market = &h.engine.markets()[&OIL];
    assert_eq!((market.pre_open, market.open), (Some(PreOpen { from: tuesday(16, 55), until: tuesday(17, 0) }), false));

    // Market orders wait, each resting as an order of its own kind: B's sell, quoted at the last price, and A's
    // reduce-only sell. Nothing fills.
    h.advance(60_000);
    let b_sell = trade(&mut h, &b, OIL, Side::Sell, "100", "70");
    let a_close = reduce(&mut h, &a, OIL, Side::Sell, "400", "70");
    for events in [&b_sell, &a_close] {
        assert!(fills(events).is_empty() && accepted(events).len() == 1, "{events:?}");
    }
    let waiting = &h.engine.accounts()[&b.account].orders[&accepted(&b_sell)[0]];
    assert!(matches!(waiting.kind, OrderKind::Market { .. }), "{waiting:?}");

    // At the open the first price, 68, reopens oil: A's reduce-only sell fills first, then B's sell, both at
    // index 68. B's sell fills though 68 is more than its 20 bp bound from the 70 it quoted: it was placed with
    // no price to quote.
    h.advance_to(tuesday(17, 0));
    let events = h.price(OIL, "68");
    assert_eq!(reopened_at(&events, OIL), Some(f("68")), "{events:?}");
    let filled: Vec<_> = fills(&events).iter().map(|fill| (fill.order_id, fill.index)).collect();
    assert_eq!(filled, [(accepted(&a_close)[0], f("68")), (accepted(&b_sell)[0], f("68"))], "{events:?}");
    let market = &h.engine.markets()[&OIL];
    assert_eq!((market.pre_open, market.open), (None, true));
    assert!(h.engine.accounts()[&b.account].orders.is_empty());
    // From then on a market order fills at once, as before.
    only_fill(&trade(&mut h, &b, OIL, Side::Buy, "100", "68"));
}

#[test]
fn a_reopening_fills_reduce_only_orders_and_triggered_closes_first_then_the_rest_in_sequence_order() {
    let (mut h, a, b) = genesis();
    let (c, d) = (client(&mut h, 3, "100000"), client(&mut h, 4, "100000"));
    h.advance_to(tuesday(10, 0));
    h.price(OIL, "70");
    // A holds 1,000 long with a stop loss at 69 and D 500 long; C rests a sell stop at 69 that opens a short, and B
    // a buy limit at 68.5 that opens a long, each placed before the window.
    only_fill(&open_with(&mut h, &a, OIL, Side::Buy, "1000", "70", levels(None, Some("69"))));
    only_fill(&trade(&mut h, &d, OIL, Side::Buy, "500", "70"));
    let c_stop = accepted(&rest(&mut h, &c, OIL, Side::Sell, "100", OrderKind::Stop { price: f("69") }))[0];
    let b_limit = accepted(&rest(&mut h, &b, OIL, Side::Buy, "100", OrderKind::Limit { price: f("68.5") }))[0];
    // In the window B's market buy arrives before A's and D's reduce-only sells.
    h.advance_to(tuesday(16, 56));
    let b_buy = accepted(&trade(&mut h, &b, OIL, Side::Buy, "50", "70"))[0];
    let a_close = accepted(&reduce(&mut h, &a, OIL, Side::Sell, "400", "70"))[0];
    let d_close = accepted(&reduce(&mut h, &d, OIL, Side::Sell, "200", "70"))[0];
    assert!(c_stop < b_limit && b_limit < b_buy && b_buy < a_close && a_close < d_close);

    h.advance_to(tuesday(17, 0));
    let events = h.price(OIL, "68");
    let filled: Vec<_> = fills(&events).iter().map(|fill| (fill.account, fill.order_id, fill.qty)).collect();
    // A's stop loss, set before A's reduce-only sell, closes all 1,000 first, which leaves the sell nothing to reduce;
    // D's reduce-only sell fills next, ahead of the orders placed before it, then the others in order id order:
    // C's stop, B's limit, B's market buy.
    let level = filled[0].1;
    let expected = [
        (a.account, level, f("1000")),
        (d.account, d_close, f("200")),
        (c.account, c_stop, f("100")),
        (b.account, b_limit, f("100")),
        (b.account, b_buy, f("50")),
    ];
    assert_eq!(filled, expected, "{events:?}");
    let cancelled = Event::OrderCancelled { account: a.account, order_id: a_close, reason: CancelReason::Unfillable };
    assert!(events.contains(&cancelled), "{events:?}");
    assert!(fills(&events).iter().all(|fill| fill.index == f("68")), "{events:?}");
    // The reopening takes its orders, its levels and each close one a unit.
    replay_both_ways(&h.log);
}

#[test]
fn margin_is_checked_fill_by_fill_in_sequence_order_at_the_reopening() {
    let (mut h, _, _) = genesis();
    // D holds $1,000, the 1% margin of $100k: each of its two buys of 1,000 at 68 needs $680, so only the first
    // fits, and the second, unfillable at the reopening, is cancelled.
    let d = client(&mut h, 4, "1000");
    h.advance_to(tuesday(10, 0));
    h.price(OIL, "70");
    h.advance_to(tuesday(16, 57));
    let first = accepted(&trade(&mut h, &d, OIL, Side::Buy, "1000", "70"))[0];
    let second = accepted(&trade(&mut h, &d, OIL, Side::Buy, "1000", "70"))[0];
    h.advance_to(tuesday(17, 0));
    let events = h.price(OIL, "68");
    assert_eq!(only_fill(&events).order_id, first, "{events:?}");
    let cancelled = Event::OrderCancelled { account: d.account, order_id: second, reason: CancelReason::Unfillable };
    assert!(events.contains(&cancelled), "{events:?}");
    assert!(h.engine.accounts()[&d.account].orders.is_empty());
    replay_both_ways(&h.log);
}

#[test]
fn close_outs_run_at_the_reopening_price_once_its_fills_are_done() {
    let (mut h, a, b) = genesis();
    h.advance_to(tuesday(10, 0));
    h.price(OIL, "70");
    // A holds $1.96M long on its $100k, which a reopening below about 66.8 takes under its close-out level.
    only_fill(&trade(&mut h, &a, OIL, Side::Buy, "28000", "70"));
    h.advance_to(tuesday(16, 58));
    let b_buy = accepted(&trade(&mut h, &b, OIL, Side::Buy, "100", "70"))[0];
    h.advance_to(tuesday(17, 0));
    let events = h.price(OIL, "66.5");
    let filled: Vec<_> = fills(&events).iter().map(|fill| (fill.account, fill.liquidation, fill.index)).collect();
    assert_eq!(filled, [(b.account, false, f("66.5")), (a.account, true, f("66.5"))], "{events:?}");
    assert_eq!(fills(&events)[0].order_id, b_buy);
    let close_out =
        events.iter().position(|event| matches!(event, Event::CloseOut { account, .. } if *account == a.account));
    let reopened = events.iter().position(|event| matches!(event, Event::MarketReopened { .. }));
    assert!(reopened < close_out, "{events:?}");
}

#[test]
fn an_open_no_command_fell_before_reopens_through_a_window_that_has_ended() {
    let (mut h, a, _) = genesis();
    h.advance_to(tuesday(10, 0));
    h.price(OIL, "70");
    let limit = accepted(&rest(&mut h, &a, OIL, Side::Buy, "100", OrderKind::Limit { price: f("69") }))[0];
    h.advance_to(tuesday(15, 59));
    h.cmd(Command::Tick);
    // No command between the break and half a minute past the open: the first one enters a window that ended
    // at its stamp, and its price reopens oil.
    h.advance_to(tuesday(17, 0) + 30_000);
    let events = h.price(OIL, "68.5");
    assert_eq!(pre_open_until(&events, OIL), Some(tuesday(17, 0) + 30_000), "{events:?}");
    assert_eq!(reopened_at(&events, OIL), Some(f("68.5")), "{events:?}");
    assert_eq!(only_fill(&events).order_id, limit);
}

#[test]
fn with_no_windows_named_a_market_opens_on_its_first_price_as_before() {
    let (mut h, a, b) = genesis_naming(None);
    h.advance_to(tuesday(10, 0));
    h.price(OIL, "70");
    let limit = accepted(&rest(&mut h, &a, OIL, Side::Buy, "100", OrderKind::Limit { price: f("69") }))[0];
    h.advance_to(tuesday(16, 58));
    let events = trade(&mut h, &b, OIL, Side::Buy, "100", "70");
    assert_eq!(rejection(&events), &Reject::MarketClosed);
    h.advance_to(tuesday(17, 0));
    let events = h.price(OIL, "68.5");
    assert_eq!(only_fill(&events).order_id, limit);
    assert!(!events.iter().any(|event| matches!(event, Event::MarketPreOpen { .. } | Event::MarketReopened { .. })));
    assert_eq!(h.engine.markets()[&OIL].pre_open, None);
}

#[test]
fn a_closure_no_command_read_reopens_through_a_window_that_has_ended() {
    // Oil shuts for half an hour on Wednesday morning, and no command falls in the closure.
    let windows = Some(common::pre_open::windows());
    let params = ProtocolParams { pre_open: windows, ..common::toxicity::v54_params() };
    let schedule = globex(vec![period("2026-10-21 10:00", "2026-10-21 10:30")]);
    let mut h = genesis_with(ProtocolVersion::LATEST, schedule, 0, 0, params);
    let (a, b) = (client(&mut h, 1, "100000"), client(&mut h, 2, "100000"));
    h.advance_to(common::weekend::chicago(2026, 10, 21, 9, 50));
    h.price(OIL, "70");
    // B rests a buy limit at 69.5 before A sets its stop loss at 69: at a reopening the close comes first.
    let limit = accepted(&rest(&mut h, &b, OIL, Side::Buy, "100", OrderKind::Limit { price: f("69.5") }))[0];
    only_fill(&open_with(&mut h, &a, OIL, Side::Buy, "100", "70", levels(None, Some("69"))));
    h.advance_to(common::weekend::chicago(2026, 10, 21, 10, 31));
    let events = h.price(OIL, "68.5");
    let at = common::weekend::chicago(2026, 10, 21, 10, 31);
    assert_eq!(pre_open_until(&events, OIL), Some(at), "{events:?}");
    assert_eq!(reopened_at(&events, OIL), Some(f("68.5")), "{events:?}");
    let filled: Vec<_> = fills(&events).iter().map(|fill| fill.account).collect();
    assert_eq!(filled, [a.account, b.account], "{events:?}");
    assert_eq!(fills(&events)[1].order_id, limit);
}

#[test]
fn a_reopening_fills_closes_in_sequence_order_whether_orders_or_levels() {
    let (mut h, a, b) = genesis();
    let c = client(&mut h, 3, "100000");
    h.advance_to(tuesday(10, 0));
    h.price(OIL, "70");
    // A sets its stop loss before the window; B's reduce-only sell comes in the window, and C's stop loss after it.
    for client in [&a, &b, &c] {
        only_fill(&trade(&mut h, client, OIL, Side::Buy, "100", "70"));
    }
    set(&mut h, &a, OIL, levels(None, Some("69")));
    h.advance_to(tuesday(16, 56));
    let b_close = accepted(&reduce(&mut h, &b, OIL, Side::Sell, "100", "70"))[0];
    set(&mut h, &c, OIL, levels(None, Some("69")));
    let sequence = |h: &common::Harness, client: &common::Client| {
        h.engine.accounts()[&client.account].levels[&OIL].sequence.expect("set under V112")
    };
    assert!(sequence(&h, &a) < b_close && b_close < sequence(&h, &c));
    h.advance_to(tuesday(17, 0));
    let events = h.price(OIL, "68");
    let filled: Vec<_> = fills(&events).iter().map(|fill| fill.account).collect();
    assert_eq!(filled, [a.account, b.account, c.account], "{events:?}");
    replay_both_ways(&h.log);
}

#[test]
fn an_activation_starts_the_sessions_refresh_so_a_closure_before_the_first_refresh_reopens_through_a_window() {
    // A log at `V111` names the windows, oil shuts for half an hour on Wednesday morning, and the log activates the
    // latest version at 09:59, with no command in the closure.
    let params = ProtocolParams { pre_open: Some(common::pre_open::windows()), ..common::toxicity::v54_params() };
    let schedule = globex(vec![period("2026-10-21 10:00", "2026-10-21 10:30")]);
    let mut h = genesis_with(ProtocolVersion::V111, schedule, 0, 0, params);
    let a = client(&mut h, 1, "100000");
    h.advance_to(common::weekend::chicago(2026, 10, 21, 9, 50));
    h.price(OIL, "70");
    let limit = accepted(&rest(&mut h, &a, OIL, Side::Buy, "100", OrderKind::Limit { price: f("69") }))[0];
    h.advance_to(common::weekend::chicago(2026, 10, 21, 9, 59));
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST });
    let at = common::weekend::chicago(2026, 10, 21, 10, 31);
    h.advance_to(at);
    let events = h.price(OIL, "68.5");
    assert_eq!(pre_open_until(&events, OIL), Some(at), "{events:?}");
    assert_eq!(reopened_at(&events, OIL), Some(f("68.5")), "{events:?}");
    assert_eq!(only_fill(&events).order_id, limit);
}

/// Oil on Globex hours with a two-minute special session on Saturday 24 October at 09:30 Chicago, and a session window
/// of five minutes. The first command since Tuesday is a tick at 09:28, whose lookahead ends after the session does,
/// and A's market order follows at 09:29: the tick's events and the answer to A's order.
fn order_before_a_session_shorter_than_the_window(version: ProtocolVersion) -> (Vec<Event>, Vec<Event>) {
    let params = ProtocolParams { pre_open: Some(common::pre_open::windows()), ..common::toxicity::v54_params() };
    let Schedule::Weekly { tz, windows, closed_dates, closures, .. } = globex(vec![]) else {
        unreachable!("a weekly schedule")
    };
    let special_sessions = vec![period("2026-10-24 09:30", "2026-10-24 09:32")];
    let schedule = Schedule::Weekly { tz, windows, closed_dates, closures, special_sessions };
    let mut h = genesis_with(version, schedule, 0, 0, params);
    let a = client(&mut h, 1, "100000");
    h.advance_to(tuesday(10, 0));
    h.price(OIL, "70");
    h.advance_to(common::weekend::chicago(2026, 10, 24, 9, 28));
    let tick = h.cmd(Command::Tick);
    h.advance_to(common::weekend::chicago(2026, 10, 24, 9, 29));
    (tick, trade(&mut h, &a, OIL, Side::Buy, "100", "70"))
}

#[test]
fn a_session_shorter_than_the_window_still_has_one_ending_at_its_open() {
    let open = common::weekend::chicago(2026, 10, 24, 9, 30);
    let (tick, order) = order_before_a_session_shorter_than_the_window(ProtocolVersion::LATEST);
    assert_eq!(pre_open_until(&tick, OIL), Some(open), "{tick:?}");
    assert_eq!(accepted(&order).len(), 1, "{order:?}");
    let (tick, order) = order_before_a_session_shorter_than_the_window(ProtocolVersion::V112);
    assert_eq!(pre_open_until(&tick, OIL), None, "{tick:?}");
    assert_eq!(rejection(&order), &Reject::MarketClosed, "{order:?}");
}
