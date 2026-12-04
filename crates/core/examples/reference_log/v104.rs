//! The session's `V104` part: option series. A vote activates the version and sets the option bounds, and a vote
//! lists a BTC call, since votes govern listings. The operator, in office and not bound to a vote for a surface,
//! sets the volatility surface of the call's expiry, which prices it from BTC's mark; a surface outside the
//! bounds, and one for a fraction of a millisecond of an expiry, is refused. A price then moves the call's mark with the index, and a day on, with time. The series
//! never opens.

use chrono::{TimeZone, Utc};
use engine_core::Fixed;
use engine_core::command::{AdminCommand, Command};
use engine_core::event::Event;
use engine_core::market::MarketSpec;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::options::{OptionConfig, OptionKind, OptionSpec, SurfaceChange, price, vol_at};
use engine_core::params::ProtocolParams;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::MarketId;

use crate::common::{BTC, Harness, f};
use crate::v76::office_seed;
use crate::v81::{applied, scheduled};

/// This part's first proposal id.
const PROPOSAL: u64 = 304;
/// The call's market id.
const CALL: MarketId = 94;
const DAY_MS: i64 = 86_400_000;

fn bounds() -> OptionConfig {
    OptionConfig {
        min_vol: f("0.2"),
        max_vol: f("3"),
        max_skew: f("2"),
        max_curvature: f("10"),
        max_level_step: f("0.1"),
        surface_ttl_ms: 600_000,
        max_series: 100,
    }
}

/// Activates `V104` and sets the bounds by vote, lists a call by vote, then the surface and marks above.
pub(crate) fn session(h: &mut Harness) {
    settle(h);
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V104 };
    let options = AdminCommand::SetParams(ProtocolParams {
        options: Some(bounds()),
        ..h.engine.baseline_params().expect("the parameters are set")
    });
    scheduled(h, PROPOSAL, &activation);
    scheduled(h, PROPOSAL + 1, &options);
    h.advance(NOTICE_MS);
    settle(h);
    applied(h, PROPOSAL, activation);
    applied(h, PROPOSAL + 1, options);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V104);
    // An activation leaves the rollovers its notice spanned to the next command.
    h.cmd(Command::Tick);
    let start = h.engine.markets()[&BTC].mark.expect("BTC has traded");
    h.price(BTC, &start.to_string());

    let expiry = Utc.timestamp_millis_opt(h.ts + 30 * DAY_MS).unwrap();
    let spec = MarketSpec {
        id: CALL,
        symbol: "BTC-30D-CALL".into(),
        option: Some(OptionSpec { underlying: BTC, kind: OptionKind::Call, strike: start, expiry }),
        // A series offers no guaranteed stops, which BTC's listing names from `V97`.
        guaranteed_stop: None,
        ..h.engine.markets()[&BTC].spec.clone()
    };
    let listing = AdminCommand::UpsertMarket(spec);
    scheduled(h, PROPOSAL + 2, &listing);
    h.advance(NOTICE_MS);
    settle(h);
    applied(h, PROPOSAL + 2, listing);
    let call = &h.engine.markets()[&CALL];
    assert!(call.mark.is_none() && !call.open, "a listed series has no mark yet and never opens");

    // A surface outside the bounds is refused; one inside prices the call at BTC's mark.
    let surface = |level: &str| {
        AdminCommand::SetOptionSurface(SurfaceChange {
            underlying: BTC,
            expiry,
            level: f(level),
            skew: f("-0.2"),
            curvature: f("0.5"),
        })
    };
    let events = h.operate_as(office_seed(h), surface("5"));
    assert!(matches!(events.last(), Some(Event::AdminRejected { reason }) if reason.contains("outside")), "{events:?}");
    let events = h.operate_as(office_seed(h), surface("0.6"));
    assert_eq!(events.last(), Some(&Event::AdminApplied), "{events:?}");
    // An expiry with a fraction of a millisecond is refused, not merged into the whole one.
    let fraction = AdminCommand::SetOptionSurface(SurfaceChange {
        underlying: BTC,
        expiry: expiry + chrono::Duration::nanoseconds(1),
        level: f("0.6"),
        skew: f("-0.2"),
        curvature: f("0.5"),
    });
    let events = h.operate_as(office_seed(h), fraction);
    assert!(
        matches!(events.last(), Some(Event::AdminRejected { reason }) if reason.contains("whole millisecond")),
        "{events:?}"
    );
    let mark_at = |h: &Harness, spot: Fixed| {
        let held = h.engine.option_surface(BTC, expiry.timestamp_millis()).expect("set above");
        let vol = vol_at(&bounds(), held, spot, start).expect("in range");
        price(OptionKind::Call, spot, start, vol, expiry.timestamp_millis() - h.ts).expect("in range")
    };
    assert_eq!(h.engine.markets()[&CALL].mark, Some(mark_at(h, start)));

    // The mark follows the index, and a day on, time.
    let higher = start + start.mul_bps(200);
    h.advance(1_000);
    h.price(BTC, &higher.to_string());
    let moved = h.engine.markets()[&CALL].mark.expect("priced");
    assert_eq!(Some(moved), Some(mark_at(h, higher)));
    h.advance(DAY_MS);
    settle(h);
    let events = h.operate_as(office_seed(h), surface("0.6"));
    assert_eq!(events.last(), Some(&Event::AdminApplied), "{events:?}");
    h.price(BTC, &higher.to_string());
    let later = h.engine.markets()[&CALL].mark.expect("priced");
    assert!(later < moved, "a day of time value is gone: {later} against {moved}");
    assert_eq!(later, mark_at(h, higher));
    assert!(!h.engine.markets()[&CALL].open);
}

/// Ticks until no senior-notes catch-up is left deferred (`V100`), so the next command applies in full.
fn settle(h: &mut Harness) {
    while h.cmd(Command::Tick).iter().any(|event| matches!(event, Event::CatchUpDeferred { .. })) {}
}
