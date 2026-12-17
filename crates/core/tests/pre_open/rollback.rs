//! The window after a rollback: the node's `ResumeAfterRollback` is recorded and runs every market into its window,
//! in which nothing fills or is marked while orders, cancels and level changes are taken, until the reopening fills
//! at one price; a window that overlaps an open runs to the later end; and what the engine refuses.

use engine_core::command::OrderKind;
use engine_core::event::{Event, Reject};
use engine_core::params::ProtocolParams;
use engine_core::pre_open::{PreOpenWindows, RollbackRecord};
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;
use engine_core::weekend::WeekendGap;

use crate::common::close_spread::{reduce, rest, trade};
use crate::common::events::{fills, only_fill, rejection};
use crate::common::levels::{levels, open_with, set};
use crate::common::portfolio::{pairs, params_with};
use crate::common::pre_open::{
    ROLLBACK_MS, accepted, cancel, genesis, genesis_naming, pre_open_until, reopened_at, resume, rollback, tuesday,
};
use crate::common::toxicity::v54_params;
use crate::common::weekend::{GOLD, NIKKEI, OIL, OIL_WEEKEND_BPS, chicago, client, genesis_with, globex};
use crate::common::{AAPL, BTC, ETH, USDJPY, f};

#[test]
fn a_rollback_is_recorded_and_runs_every_market_into_its_window() {
    let (mut h, _, _) = genesis();
    h.advance_to(tuesday(10, 0));
    h.price(BTC, "100000");
    let checkpoint = h.log.len() as u64 - 1;
    let from = h.ts;
    h.advance(5 * 60_000);
    let resumed = rollback(checkpoint, from, from + 60_000);
    let events = resume(&mut h, resumed.clone());
    assert_eq!(events.first(), Some(&Event::RolledBack(resumed.clone())), "{events:?}");
    let record = RollbackRecord {
        checkpoint_seq: checkpoint,
        checkpoint_root: resumed.checkpoint_root,
        from_ms: from,
        to_ms: from + 60_000,
        resumed_at_ms: h.ts,
    };
    assert_eq!(h.engine.rollback(), Some(&record));
    let until = h.ts + ROLLBACK_MS;
    for market in [BTC, ETH, AAPL, OIL, GOLD, USDJPY, NIKKEI] {
        assert_eq!(pre_open_until(&events, market), Some(until), "market {market}: {events:?}");
        assert_eq!(h.engine.markets()[&market].pre_open.map(|window| window.until), Some(until));
        assert!(!h.engine.markets()[&market].open, "market {market} reads as shut in its window");
    }
    assert!(events.contains(&Event::MarketClosed { market: BTC }), "{events:?}");
    // The command runs alone: nothing is marked or processed in it.
    assert!(!events.iter().any(|event| matches!(event, Event::Fill(_) | Event::StressChanged { .. })), "{events:?}");
}

#[test]
fn nothing_fills_or_is_marked_in_a_rollback_window_and_the_reopening_fills_at_one_price() {
    let (mut h, a, b) = genesis();
    let c = client(&mut h, 3, "100000");
    h.advance_to(tuesday(10, 0));
    h.price(BTC, "100000");
    // A holds 1 BTC long with a stop loss at 99,000; B rests a buy limit at 98,000; C holds 9 BTC long on its
    // $100k, which 93,000 takes under its close-out level.
    only_fill(&open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", levels(None, Some("99000"))));
    let limit = accepted(&rest(&mut h, &b, BTC, Side::Buy, "0.5", OrderKind::Limit { price: f("98000") }))[0];
    only_fill(&trade(&mut h, &c, BTC, Side::Buy, "9", "100000"));
    let checkpoint = h.log.len() as u64 - 1;
    h.advance(60_000);
    resume(&mut h, rollback(checkpoint, tuesday(10, 0), tuesday(10, 0) + 30_000));
    let end = h.ts + ROLLBACK_MS;

    // BTC trades at 93,000 in the window: no stop, limit or close-out fills, and the mark stays where it was.
    h.advance(60_000);
    let events = h.price(BTC, "93000");
    assert!(fills(&events).is_empty() && !events.iter().any(|e| matches!(e, Event::CloseOut { .. })), "{events:?}");
    assert_eq!(h.engine.markets()[&BTC].mark, Some(f("100000")));
    // B's market buy waits, and B cancels the limit it no longer wants; A moves its stop loss down.
    let b_buy = accepted(&trade(&mut h, &b, BTC, Side::Buy, "0.2", "100000"))[0];
    let events = cancel(&mut h, &b, limit);
    assert!(events.iter().any(|e| matches!(e, Event::OrderCancelled { order_id, .. } if *order_id == limit)));
    let events = set(&mut h, &a, BTC, levels(None, Some("96500")));
    assert!(events.iter().any(|e| matches!(e, Event::PositionLevelsSet { .. })), "{events:?}");
    h.advance_to(end - 1_000);
    let events = h.price(BTC, "93000");
    assert!(fills(&events).is_empty() && h.engine.markets()[&BTC].pre_open.is_some(), "{events:?}");

    // At the window's end BTC reopens at 93,000: A's stop loss, a triggered close, then B's buy, each at 93,000,
    // then C's close-out at the same price.
    h.advance_to(end);
    let events = h.price(BTC, "93000");
    assert_eq!(reopened_at(&events, BTC), Some(f("93000")), "{events:?}");
    let filled: Vec<_> = fills(&events).iter().map(|fill| (fill.account, fill.liquidation, fill.index)).collect();
    let at = f("93000");
    assert_eq!(filled, [(a.account, false, at), (b.account, false, at), (c.account, true, at)], "{events:?}");
    assert_eq!(fills(&events)[1].order_id, b_buy);
    assert_eq!(h.engine.markets()[&BTC].mark, Some(at));
}

#[test]
fn a_window_no_command_falls_in_reopens_on_the_index_last_processed_before_it() {
    // A half-second window after a rollback, inside BTC's second of quote freshness.
    let windows = PreOpenWindows { rollback_ms: 500, ..crate::common::pre_open::windows() };
    let (mut h, a, _) = genesis_naming(Some(windows));
    h.advance_to(tuesday(10, 0));
    h.price(BTC, "100000");
    let checkpoint = h.log.len() as u64 - 1;
    h.advance(100);
    resume(&mut h, rollback(checkpoint, tuesday(10, 0), tuesday(10, 0)));
    // The resumption ran alone and no command came in its window: the first command after it, a tick, finds BTC at
    // the index it was last processed at, from the quotes before the rollback, and still reopens it there.
    h.advance(600);
    let events = h.cmd(engine_core::command::Command::Tick);
    assert_eq!(reopened_at(&events, BTC), Some(f("100000")), "{events:?}");
    assert_eq!(h.engine.markets()[&BTC].pre_open, None);
    only_fill(&trade(&mut h, &a, BTC, Side::Buy, "0.1", "100000"));
}

#[test]
fn a_rollback_window_that_overlaps_an_open_runs_to_the_later_end() {
    let (mut h, a, b) = genesis();
    h.advance_to(tuesday(10, 0));
    h.price(OIL, "70");
    // Resumed at 16:40, oil's window runs to 17:10, past its 17:00 open, whose own window ends sooner.
    h.advance_to(tuesday(16, 40));
    let checkpoint = h.log.len() as u64 - 1;
    let events = resume(&mut h, rollback(checkpoint, tuesday(10, 0), tuesday(16, 0)));
    assert_eq!(pre_open_until(&events, OIL), Some(tuesday(17, 10)));
    let a_buy = accepted(&trade(&mut h, &a, OIL, Side::Buy, "100", "70"))[0];
    h.advance_to(tuesday(16, 55));
    assert_eq!(pre_open_until(&h.cmd(engine_core::command::Command::Tick), OIL), None);
    // Oil quotes from its open, and stays in its window until 17:10.
    h.advance_to(tuesday(17, 0));
    let events = h.price(OIL, "68");
    assert!(fills(&events).is_empty() && reopened_at(&events, OIL).is_none(), "{events:?}");
    h.advance_to(tuesday(17, 5));
    let b_buy = accepted(&trade(&mut h, &b, OIL, Side::Buy, "100", "68"))[0];
    h.advance_to(tuesday(17, 10));
    let events = h.price(OIL, "68.5");
    assert_eq!(reopened_at(&events, OIL), Some(f("68.5")), "{events:?}");
    let filled: Vec<_> = fills(&events).iter().map(|fill| (fill.order_id, fill.index)).collect();
    assert_eq!(filled, [(a_buy, f("68.5")), (b_buy, f("68.5"))], "{events:?}");
}

#[test]
fn an_open_whose_window_ends_after_a_rollback_window_reopens_at_the_open() {
    let (mut h, a, _) = genesis();
    h.advance_to(tuesday(10, 0));
    h.price(OIL, "70");
    // Resumed at 16:20, while oil is shut: its window after the rollback ends at 16:50, and oil waits for its
    // reopening price; its open's window then runs it to 17:00.
    h.advance_to(tuesday(16, 20));
    let checkpoint = h.log.len() as u64 - 1;
    let events = resume(&mut h, rollback(checkpoint, tuesday(10, 0), tuesday(16, 0)));
    assert_eq!(pre_open_until(&events, OIL), Some(tuesday(16, 50)));
    h.advance_to(tuesday(16, 55));
    assert_eq!(pre_open_until(&h.cmd(engine_core::command::Command::Tick), OIL), Some(tuesday(17, 0)));
    let a_buy = accepted(&trade(&mut h, &a, OIL, Side::Buy, "100", "70"))[0];
    h.advance_to(tuesday(17, 0));
    let events = h.price(OIL, "68");
    assert_eq!(reopened_at(&events, OIL), Some(f("68")));
    assert_eq!(only_fill(&events).order_id, a_buy);
}

#[test]
fn a_weekend_gap_starting_in_a_rollback_window_closes_nothing_out() {
    let windows = Some(crate::common::pre_open::windows());
    // Under per-position margin, and under portfolio margin's weekend close-out with oil and gold grouped.
    for params in [v54_params(), params_with(pairs(5_000))] {
        let mut h = genesis_with(
            ProtocolVersion::LATEST,
            globex(vec![]),
            OIL_WEEKEND_BPS,
            0,
            ProtocolParams { pre_open: windows, ..params },
        );
        let a = client(&mut h, 1, "100000");
        h.price(OIL, "70");
        // A's $1.96M long at the 1% band is under its 7.5% weekend margin, which closes it out when the gap starts.
        only_fill(&trade(&mut h, &a, OIL, Side::Buy, "28000", "70"));
        let close = chicago(2026, 10, 23, 16, 0);
        h.advance_to(close - 10 * 60_000);
        h.price(OIL, "70");
        let checkpoint = h.log.len() as u64 - 1;
        resume(&mut h, rollback(checkpoint, close - 20 * 60_000, close - 11 * 60_000));
        // The gap starts in the window, where nothing fills: A keeps its long, and the gap's close-out has passed.
        h.advance_to(close + 60_000);
        let events = h.cmd(engine_core::command::Command::Tick);
        let closed = events.iter().any(|e| matches!(e, Event::CloseOut { .. }));
        assert!(fills(&events).is_empty() && !closed, "{events:?}");
        assert_eq!(h.engine.accounts()[&a.account].positions[&OIL].qty, f("28000"));
        assert!(matches!(h.engine.markets()[&OIL].weekend, Some(WeekendGap { closed_out: true, .. })));
    }
}

#[test]
fn a_weekend_close_out_a_catch_up_owes_runs_though_the_market_reopens_through_a_window() {
    let windows = Some(crate::common::pre_open::windows());
    // Under per-position margin, and under portfolio margin's weekend close-out with oil and gold grouped.
    for params in [v54_params(), params_with(pairs(5_000))] {
        let mut h = genesis_with(
            ProtocolVersion::LATEST,
            globex(vec![]),
            OIL_WEEKEND_BPS,
            0,
            ProtocolParams { pre_open: windows, ..params },
        );
        let a = client(&mut h, 1, "100000");
        // A's $1.96M long at the 1% band, opened on Thursday, is under its 7.5% weekend margin; oil is last processed
        // open on Friday afternoon.
        h.advance_to(chicago(2026, 10, 22, 10, 0));
        h.price(OIL, "70");
        only_fill(&trade(&mut h, &a, OIL, Side::Buy, "28000", "70"));
        h.advance_to(chicago(2026, 10, 23, 13, 0));
        h.price(OIL, "70");
        // The next command comes after Sunday's open: the catch-up closes A out at the gap's start, before the
        // market enters the window its reopening goes through.
        h.advance_to(chicago(2026, 10, 25, 17, 1));
        let events = h.cmd(engine_core::command::Command::Tick);
        assert!(events.iter().any(|e| matches!(e, Event::CloseOut { .. })), "{events:?}");
        assert_eq!(h.engine.accounts()[&a.account].positions.get(&OIL), None);
        assert!(h.engine.markets()[&OIL].pre_open.is_some() && !h.engine.markets()[&OIL].open);
    }
}

#[test]
fn a_weekend_close_out_owed_from_before_a_resumption_runs_though_the_resumption_opened_a_window() {
    let windows = Some(crate::common::pre_open::windows());
    // Under per-position margin, and under portfolio margin's weekend close-out with oil and gold grouped.
    for params in [v54_params(), params_with(pairs(5_000))] {
        let mut h = genesis_with(
            ProtocolVersion::LATEST,
            globex(vec![]),
            OIL_WEEKEND_BPS,
            0,
            ProtocolParams { pre_open: windows, ..params },
        );
        let a = client(&mut h, 1, "100000");
        // A's $1.96M long at the 1% band, opened on Thursday, is under its 7.5% weekend margin.
        h.advance_to(chicago(2026, 10, 22, 10, 0));
        h.price(OIL, "70");
        only_fill(&trade(&mut h, &a, OIL, Side::Buy, "28000", "70"));
        let close = chicago(2026, 10, 23, 16, 0);
        h.advance_to(close - 10 * 60_000);
        h.price(OIL, "70");
        let checkpoint = h.log.len() as u64 - 1;
        // The node resumes ten minutes after the gap's start, from the checkpoint before it: the gap's close-out, which
        // no command has walked, runs at the next command though oil is in the resumption's window.
        h.advance_to(close + 10 * 60_000);
        resume(&mut h, rollback(checkpoint, close - 10 * 60_000, close + 5 * 60_000));
        h.advance_to(close + 11 * 60_000);
        let events = h.cmd(engine_core::command::Command::Tick);
        assert!(events.iter().any(|e| matches!(e, Event::CloseOut { .. })), "{events:?}");
        assert_eq!(h.engine.accounts()[&a.account].positions.get(&OIL), None);
    }
}

#[test]
fn a_level_an_order_after_the_closes_brings_within_reach_fills_before_the_next_order() {
    // House NAV of 100m and a 50% BTC cap, and level 1 at 80% use, which doubles a close's band and floors it at 5bp.
    let (mut h, _, _) = genesis();
    let (c, d, x) = (client(&mut h, 3, "10000000"), client(&mut h, 4, "10000000"), client(&mut h, 5, "10000000"));
    let y = client(&mut h, 6, "10000000");
    let (first, second) = if c.account < d.account { (c, d) } else { (d, c) };
    h.price(BTC, "101000");
    only_fill(&trade(&mut h, &x, BTC, Side::Sell, "105", "101000"));
    only_fill(&trade(&mut h, &first, BTC, Side::Buy, "210", "101000"));
    only_fill(&trade(&mut h, &second, BTC, Side::Buy, "210", "101000"));
    let (checkpoint, now) = (h.log.len() as u64 - 1, h.ts);
    resume(&mut h, rollback(checkpoint, now - 1_000, now));
    // In the window the later account sets its stop loss first; Y's buy and then X's, neither reduce-only, wait.
    assert!(!set(&mut h, &second, BTC, levels(None, Some("99930"))).is_empty());
    assert!(!set(&mut h, &first, BTC, levels(None, Some("99930"))).is_empty());
    let [y_buy] = accepted(&trade(&mut h, &y, BTC, Side::Buy, "105", "101000"))[..] else { panic!("one order") };
    let [x_buy] = accepted(&trade(&mut h, &x, BTC, Side::Buy, "1", "101000"))[..] else { panic!("one order") };
    // At 100,000 Y's buy takes the house to 84% of its cap, level 1, where both stops are within reach: they fill
    // in the order they were set before X's buy, which was placed after Y's.
    h.advance_to(now + ROLLBACK_MS);
    let events = h.price(BTC, "100000");
    assert!(events.contains(&Event::StressChanged { market: BTC, level: 1 }), "{events:?}");
    let filled: Vec<_> = fills(&events).iter().map(|fill| (fill.account, fill.order_id)).collect();
    let accounts: Vec<_> = filled.iter().map(|(account, _)| *account).collect();
    assert_eq!(accounts, [y.account, second.account, first.account, x.account], "{events:?}");
    assert_eq!((filled[0].1, filled[3].1), (y_buy, x_buy));
}

#[test]
fn a_level_a_close_takes_out_of_reach_fires_once_a_later_fill_brings_it_back() {
    let (mut h, _, _) = genesis();
    let a = client(&mut h, 3, "20000000");
    h.price(BTC, "101000");
    only_fill(&trade(&mut h, &a, BTC, Side::Buy, "100", "101000"));
    let (checkpoint, now) = (h.log.len() as u64 - 1, h.ts);
    resume(&mut h, rollback(checkpoint, now - 1_000, now));
    // In the window A sells 80 reduce-only, sets a stop loss at 99,975, then buys 80 back.
    let [sell] = accepted(&reduce(&mut h, &a, BTC, Side::Sell, "80", "101000"))[..] else { panic!("one order") };
    assert!(!set(&mut h, &a, BTC, levels(None, Some("99975"))).is_empty());
    let [buy] = accepted(&trade(&mut h, &a, BTC, Side::Buy, "80", "101000"))[..] else { panic!("one order") };
    // At 100,000 a close of 100 pays over 2.5bp, reaching the stop. The sell, first in sequence, leaves 20, whose close
    // does not reach it, so the stop waits; the buy takes the position back to 100, and the stop then fires.
    h.advance_to(now + ROLLBACK_MS);
    let events = h.price(BTC, "100000");
    let filled: Vec<_> = fills(&events).iter().map(|fill| (fill.order_id, fill.qty)).collect();
    assert_eq!(filled.len(), 3, "{events:?}");
    assert_eq!((filled[0], filled[1], filled[2].1), ((sell, f("80")), (buy, f("80")), f("100")), "{events:?}");
    assert_eq!(h.engine.accounts()[&a.account].positions.get(&BTC), None);
}

#[test]
fn a_second_resumption_keeps_the_window_the_first_opened_over_a_weekend_gap_start() {
    let windows = Some(crate::common::pre_open::windows());
    // Under per-position margin, and under portfolio margin's weekend close-out with oil and gold grouped.
    for params in [v54_params(), params_with(pairs(5_000))] {
        let mut h = genesis_with(
            ProtocolVersion::LATEST,
            globex(vec![]),
            OIL_WEEKEND_BPS,
            0,
            ProtocolParams { pre_open: windows, ..params },
        );
        let a = client(&mut h, 1, "100000");
        h.advance_to(chicago(2026, 10, 22, 10, 0));
        h.price(OIL, "70");
        only_fill(&trade(&mut h, &a, OIL, Side::Buy, "28000", "70"));
        let close = chicago(2026, 10, 23, 16, 0);
        h.advance_to(close - 15 * 60_000);
        h.price(OIL, "70");
        // A first resumption at 15:50 opens a window to 16:20; a second, at 16:10 from a checkpoint after it, keeps
        // that window, which covers the gap's start at 16:00: nothing closes out there.
        let checkpoint = h.log.len() as u64 - 1;
        h.advance_to(close - 10 * 60_000);
        resume(&mut h, rollback(checkpoint, close - 15 * 60_000, close - 11 * 60_000));
        let checkpoint = h.log.len() as u64 - 1;
        h.advance_to(close + 10 * 60_000);
        resume(&mut h, rollback(checkpoint, close - 10 * 60_000, close + 5 * 60_000));
        assert_eq!(h.engine.markets()[&OIL].pre_open.map(|window| window.from), Some(close - 10 * 60_000));
        h.advance_to(close + 11 * 60_000);
        let events = h.cmd(engine_core::command::Command::Tick);
        assert!(!events.iter().any(|e| matches!(e, Event::CloseOut { .. })), "{events:?}");
        assert_eq!(h.engine.accounts()[&a.account].positions[&OIL].qty, f("28000"));
    }
}

#[test]
fn a_level_a_close_brings_within_reach_fills_in_sequence_order_among_the_closes_left() {
    // House NAV of 100m and a 50% BTC cap, and level 1 at 80% use, which doubles a close's band and floors it at 5bp.
    let (mut h, _, _) = genesis();
    let (c, d, x) = (client(&mut h, 3, "10000000"), client(&mut h, 4, "10000000"), client(&mut h, 5, "10000000"));
    let (first, second) = if c.account < d.account { (c, d) } else { (d, c) };
    h.price(BTC, "101000");
    only_fill(&trade(&mut h, &x, BTC, Side::Sell, "105", "101000"));
    only_fill(&trade(&mut h, &first, BTC, Side::Buy, "210", "101000"));
    only_fill(&trade(&mut h, &second, BTC, Side::Buy, "210", "101000"));
    let (checkpoint, now) = (h.log.len() as u64 - 1, h.ts);
    resume(&mut h, rollback(checkpoint, now - 1_000, now));
    // In the window the later account sets its stop loss first, and X's reduce-only buy waits.
    assert!(!set(&mut h, &second, BTC, levels(None, Some("99930"))).is_empty());
    assert!(!set(&mut h, &first, BTC, levels(None, Some("99930"))).is_empty());
    assert_eq!(accepted(&reduce(&mut h, &x, BTC, Side::Buy, "105", "101000")).len(), 1);
    // At 100,000 a close of 210 pays under 5bp, short of the stops. X's buy takes the house to 84% of its cap, level
    // 1, where the close pays near twice that, reaching both: they fill in the order they were set, not account order.
    h.advance_to(now + ROLLBACK_MS);
    let events = h.price(BTC, "100000");
    assert!(events.contains(&Event::StressChanged { market: BTC, level: 1 }), "{events:?}");
    let accounts: Vec<_> = fills(&events).iter().map(|fill| fill.account).collect();
    assert_eq!(accounts, [x.account, second.account, first.account], "{events:?}");
}

#[test]
fn with_no_windows_named_a_rollback_is_recorded_and_no_market_enters_one() {
    let (mut h, _, _) = genesis_naming(None);
    h.advance_to(tuesday(10, 0));
    h.price(BTC, "100000");
    let checkpoint = h.log.len() as u64 - 1;
    let events = resume(&mut h, rollback(checkpoint, tuesday(10, 0), tuesday(10, 0)));
    assert!(matches!(events[..], [Event::RolledBack(_)]), "{events:?}");
    assert!(h.engine.rollback().is_some() && h.engine.markets()[&BTC].pre_open.is_none());
}

#[test]
fn a_rollback_naming_no_earlier_checkpoint_or_a_span_that_cannot_be_is_refused() {
    let (mut h, _, _) = genesis();
    h.advance_to(tuesday(10, 0));
    let seq = h.log.len() as u64;
    let refused = |h: &mut crate::common::Harness, checkpoint, from, to, reason: &str| {
        let events = resume(h, rollback(checkpoint, from, to));
        assert!(matches!(&events[..], [Event::RollbackRefused { reason: r }] if r.contains(reason)), "{events:?}");
        assert!(h.engine.rollback().is_none() && h.engine.markets()[&BTC].pre_open.is_none());
    };
    refused(&mut h, seq, tuesday(9, 0), tuesday(9, 30), "is not before this command's seq");
    refused(&mut h, seq - 1, tuesday(9, 30), tuesday(9, 0), "must start by the sequenced time");
    refused(&mut h, seq - 1, tuesday(10, 0) + 1, tuesday(10, 1), "must start by the sequenced time");
}

#[test]
fn a_rollback_before_v112_is_refused() {
    let mut h = genesis_with(ProtocolVersion::V111, globex(vec![]), 0, 0, v54_params());
    let checkpoint = h.log.len() as u64 - 1;
    let now = h.ts;
    let events = resume(&mut h, rollback(checkpoint, now, now));
    assert!(
        matches!(&events[..], [Event::RollbackRefused { reason }] if reason.contains("needs protocol V112")),
        "{events:?}"
    );
    assert!(h.engine.rollback().is_none());
}

#[test]
fn a_shut_market_whose_rollback_window_ended_takes_no_market_order_until_its_next_window() {
    let (mut h, a, b) = genesis();
    h.advance_to(tuesday(10, 0));
    h.price(OIL, "70");
    // Resumed at 15:40: oil's window runs to 16:10, and oil shuts for its break at 16:00.
    h.advance_to(tuesday(15, 40));
    let checkpoint = h.log.len() as u64 - 1;
    resume(&mut h, rollback(checkpoint, tuesday(10, 0), tuesday(15, 0)));
    let waiting = accepted(&trade(&mut h, &a, OIL, Side::Buy, "100", "70"))[0];
    // From 16:10 oil is shut with its window over: a market order is refused as in any closure, and the order taken
    // in the window still waits for the reopening.
    h.advance_to(tuesday(16, 30));
    assert_eq!(rejection(&trade(&mut h, &b, OIL, Side::Buy, "100", "70")), &Reject::MarketClosed);
    h.advance_to(tuesday(16, 56));
    accepted(&trade(&mut h, &b, OIL, Side::Buy, "50", "70"));
    h.advance_to(tuesday(17, 0));
    let events = h.price(OIL, "68");
    assert_eq!(reopened_at(&events, OIL), Some(f("68")), "{events:?}");
    assert_eq!(fills(&events).len(), 2, "{events:?}");
    assert_eq!(fills(&events)[0].order_id, waiting);
}

#[test]
fn a_market_whose_window_ended_with_no_price_reads_shut_and_takes_level_changes_until_it_reopens() {
    let (mut h, a, _) = genesis();
    h.advance_to(tuesday(10, 0));
    h.price(BTC, "100000");
    only_fill(&open_with(&mut h, &a, BTC, Side::Buy, "1", "100000", levels(None, Some("99000"))));
    let checkpoint = h.log.len() as u64 - 1;
    let events = resume(&mut h, rollback(checkpoint, tuesday(10, 0), tuesday(10, 0)));
    let until = pre_open_until(&events, BTC).expect("BTC enters its window");
    // The window ends with no fresh quote: BTC reads shut and keeps its window, and a stop loss moves from its mark.
    h.advance_to(until + 5_000);
    let events = h.cmd(engine_core::command::Command::Tick);
    assert!(!events.contains(&Event::MarketOpened { market: BTC }), "{events:?}");
    let market = &h.engine.markets()[&BTC];
    assert!(!market.open && market.pre_open.is_some());
    let events = set(&mut h, &a, BTC, levels(None, Some("98000")));
    assert!(events.iter().any(|e| matches!(e, Event::PositionLevelsSet { .. })), "{events:?}");
    // The first price reopens it there, and the moved stop loss fires on it.
    h.advance(1_000);
    let events = h.price(BTC, "97000");
    assert_eq!(reopened_at(&events, BTC), Some(f("97000")), "{events:?}");
    assert!(events.contains(&Event::MarketOpened { market: BTC }), "{events:?}");
    assert_eq!(only_fill(&events).account, a.account);
}
