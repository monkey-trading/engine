//! The weekend gap's close-out beside the pre-open windows: a window covering the gap's start closes nothing out,
//! and one that began after it, a resumption's or one a catch-up enters as a market reopens, leaves the close-out
//! the catch-up owes to run, under per-position margin and portfolio margin alike.

use engine_core::command::{AdminCommand, Command};
use engine_core::corporate::{Adjustment, CorporateAction};
use engine_core::event::Event;
use engine_core::params::ProtocolParams;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;
use engine_core::weekend::WeekendGap;

use crate::common::close_spread::trade;
use crate::common::events::{fills, only_fill};
use crate::common::portfolio::{pairs, params_with};
use crate::common::pre_open::{resume, rollback, windows};
use crate::common::toxicity::v54_params;
use crate::common::weekend::{OIL, OIL_WEEKEND_BPS, chicago, client, genesis_with, globex};
use crate::common::{AAPL, Harness, f, ny};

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
fn a_weekend_close_out_owed_past_an_earlier_boundary_runs_though_the_market_reopens_through_a_window() {
    for params in [v54_params(), params_with(pairs(5_000))] {
        let mut h = oil_harness(params);
        let a = client(&mut h, 1, "100000");
        // An AAPL split captures its holders at Friday's close in New York, 15:00 in Chicago, an hour before oil's
        // weekend gap: a boundary the catch-up walks to while oil is still open.
        let split = CorporateAction {
            id: "split".into(),
            market: AAPL,
            previous_close: ny(2026, 10, 30, 16, 0),
            ex_open: ny(2026, 11, 2, 9, 30),
            adjustment: Adjustment::Split { new_units: 2, old_units: 1 },
        };
        assert!(h.operate(AdminCommand::ScheduleCorporateAction(split)).contains(&Event::AdminApplied));
        h.advance_to(chicago(2026, 10, 29, 10, 0));
        h.price(OIL, "70");
        only_fill(&trade(&mut h, &a, OIL, Side::Buy, "28000", "70"));
        h.advance_to(chicago(2026, 10, 30, 13, 0));
        h.price(OIL, "70");
        // The next command comes after Sunday's open: the capture at 15:00 finds oil open, the gap's start at 16:00
        // closes A out, and oil then reopens through a window.
        h.advance_to(chicago(2026, 11, 1, 17, 1));
        let events = h.cmd(Command::Tick);
        assert!(events.iter().any(|e| matches!(e, Event::CorporateEntitlementsCaptured { .. })), "{events:?}");
        assert!(events.iter().any(|e| matches!(e, Event::CloseOut { .. })), "{events:?}");
        assert_eq!(h.engine.accounts()[&a.account].positions.get(&OIL), None);
        assert!(h.engine.markets()[&OIL].pre_open.is_some() && !h.engine.markets()[&OIL].open);
    }
}

/// The weekend harness at the latest version with `params`, naming the launch windows, and oil's weekend margin.
fn oil_harness(params: ProtocolParams) -> Harness {
    let params = ProtocolParams { pre_open: Some(windows()), ..params };
    genesis_with(ProtocolVersion::LATEST, globex(vec![]), OIL_WEEKEND_BPS, 0, params)
}
