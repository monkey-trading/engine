//! The pre-open windows' bounds: they move only by a notice of at least seven days, the notice is spent once its
//! change applies, each window runs for at least a millisecond and at most a day, and a notice naming windows
//! needs `V112`.

use engine_core::command::AdminCommand;
use engine_core::event::Event;
use engine_core::operator_bounds::{NOTICE_MS, ParamsNotice};
use engine_core::params::ProtocolParams;
use engine_core::pre_open::{MAX_PRE_OPEN_WINDOW_MS, PreOpenWindows};
use engine_core::protocol::ProtocolVersion;

use crate::common::Harness;
use crate::common::pre_open::{SESSION_MS, genesis, windows};
use crate::common::toxicity::v54_params;
use crate::common::weekend::{genesis_with, globex};

/// The windows with a ten-minute window ending at each open.
fn longer() -> PreOpenWindows {
    PreOpenWindows { session_ms: 2 * SESSION_MS, ..windows() }
}

/// The parameters in force with `windows`.
fn with(h: &Harness, windows: Option<PreOpenWindows>) -> ProtocolParams {
    ProtocolParams { pre_open: windows, ..h.engine.params().unwrap().clone() }
}

/// The reason the admin command's events refused it.
fn refused(events: &[Event]) -> &str {
    match events.last() {
        Some(Event::AdminRejected { reason }) => reason,
        other => panic!("not refused: {other:?}"),
    }
}

#[test]
fn the_windows_move_only_by_a_notice_of_seven_days_which_their_change_spends() {
    let (mut h, _, _) = genesis();
    let events = h.operate(AdminCommand::SetParams(with(&h, Some(longer()))));
    assert!(refused(&events).contains("a pre-open window change needs a notice of at least seven days"), "{events:?}");
    let events = h.operate(AdminCommand::SetParams(with(&h, None)));
    assert!(refused(&events).contains("needs a notice"), "{events:?}");

    let due = h.ts + NOTICE_MS;
    let notice = ParamsNotice { pre_open: Some(longer()), effective_at: due, ..ParamsNotice::default() };
    assert_eq!(h.operate(AdminCommand::AnnounceParams(notice)).last(), Some(&Event::AdminApplied));
    let events = h.operate(AdminCommand::SetParams(with(&h, Some(longer()))));
    assert!(refused(&events).contains(&format!("takes effect from {due}")), "{events:?}");
    h.advance_to(due);
    assert_eq!(h.operate(AdminCommand::SetParams(with(&h, Some(longer())))).last(), Some(&Event::AdminApplied));
    assert_eq!(h.engine.params().unwrap().pre_open, Some(longer()));
    assert_eq!(h.engine.operator_bounds().notice, None.into(), "the notice named nothing else");
}

#[test]
fn each_window_runs_for_at_least_a_millisecond_and_at_most_a_day() {
    let (mut h, _, _) = genesis();
    let due = h.ts + NOTICE_MS;
    for (windows, name) in [
        (PreOpenWindows { rollback_ms: 0, ..windows() }, "rollback_ms"),
        (PreOpenWindows { session_ms: MAX_PRE_OPEN_WINDOW_MS + 1, ..windows() }, "session_ms"),
    ] {
        let notice = ParamsNotice { pre_open: Some(windows), effective_at: due, ..ParamsNotice::default() };
        let events = h.operate(AdminCommand::AnnounceParams(notice));
        assert!(refused(&events).contains(&format!("pre-open {name} must be in 1..=")), "{events:?}");
    }
    let mut params = v54_params();
    params.pre_open = Some(PreOpenWindows { session_ms: -1, ..windows() });
    assert!(params.validate().unwrap_err().contains("pre-open session_ms"));
}

#[test]
fn a_notice_of_windows_needs_v112() {
    let mut h = genesis_with(ProtocolVersion::V111, globex(vec![]), 0, 0, v54_params());
    let notice = ParamsNotice { pre_open: Some(windows()), effective_at: h.ts + NOTICE_MS, ..ParamsNotice::default() };
    let events = h.operate(AdminCommand::AnnounceParams(notice));
    assert!(refused(&events).contains("a pre-open window notice needs protocol V112"), "{events:?}");
}
