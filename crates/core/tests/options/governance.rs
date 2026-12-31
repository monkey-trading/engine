//! The option bounds' governance: a notice of seven days while rotation is off and never an immediate
//! `SetParams` (a passed vote while votes govern is in `parameter_votes/options.rs`).

use super::*;
use engine_core::operator_bounds::{NOTICE_MS, ParamsNotice};
use engine_core::options::SurfaceChange;

/// The option bounds `bounds()` with the volatility ceiling at `max_vol`.
fn bounds_up_to(max_vol: &str) -> OptionConfig {
    OptionConfig { max_vol: f(max_vol), ..bounds() }
}

fn set_bounds(h: &mut Harness, options: OptionConfig) -> Vec<Event> {
    h.operate(AdminCommand::SetParams(ProtocolParams { options: Some(options), ..h.engine.params().unwrap().clone() }))
}

fn announce_bounds(h: &mut Harness, options: OptionConfig, effective_at: i64) -> Vec<Event> {
    h.operate(AdminCommand::AnnounceParams(ParamsNotice {
        options: Some(options),
        effective_at,
        ..ParamsNotice::default()
    }))
}

#[test]
fn the_option_bounds_change_only_by_a_notice_of_seven_days_and_the_notice_is_spent() {
    let mut h = launched();
    // At once, never: a change, or a first naming after launch, is refused with no notice.
    refused(&set_bounds(&mut h, bounds_up_to("4")), "needs a notice of at least seven days");
    // A notice names the value and the time; a different value or an early time is refused.
    let at = h.ts + NOTICE_MS;
    assert_eq!(announce_bounds(&mut h, bounds_up_to("4"), at), [Event::AdminApplied]);
    refused(&set_bounds(&mut h, bounds_up_to("4")), "takes effect from");
    refused(&set_bounds(&mut h, bounds_up_to("3.5")), "needs a notice of at least seven days");
    h.advance_to(at);
    assert_eq!(set_bounds(&mut h, bounds_up_to("4")).last(), Some(&Event::AdminApplied));
    assert_eq!(h.engine.params().unwrap().options, Some(bounds_up_to("4")));
    // The notice was spent: the same change again needs a new one.
    assert_eq!(h.engine.operator_bounds().notice, None.into());
    refused(&set_bounds(&mut h, bounds()), "needs a notice of at least seven days");
    // A notice for bounds that are no bounds is refused when it is given.
    let now = h.ts;
    refused(&announce_bounds(&mut h, OptionConfig { max_series: 0, ..bounds() }, now + NOTICE_MS), "max_series");
}

#[test]
fn a_notice_for_option_bounds_needs_the_version_and_seven_days() {
    let mut old = node_genesis(ProtocolVersion::V94, common::start());
    let at = old.ts + NOTICE_MS;
    refused(&announce_bounds(&mut old, bounds(), at), "needs protocol V104");
    let mut h = launched();
    let soon = h.ts + 1_000;
    refused(&announce_bounds(&mut h, bounds_up_to("4"), soon), "no sooner than");
}

#[test]
fn a_surface_outside_tightened_bounds_can_be_replaced_by_one_inside_them() {
    let mut h = launched();
    let when = expiry(&h, 60);
    list(&mut h, series(FIRST, OptionKind::Call, "100000", when));
    let curved = AdminCommand::SetOptionSurface(SurfaceChange {
        underlying: BTC,
        expiry: when,
        level: f("0.6"),
        skew: f("0"),
        curvature: f("5"),
    });
    assert_eq!(h.operate(curved).last(), Some(&Event::AdminApplied));
    // The bounds then tighten, by notice, to no curvature at all.
    let tighter = OptionConfig { max_curvature: f("0"), ..bounds() };
    let at = h.ts + NOTICE_MS;
    assert_eq!(announce_bounds(&mut h, tighter, at), [Event::AdminApplied]);
    h.advance_to(at);
    assert_eq!(set_bounds(&mut h, tighter).last(), Some(&Event::AdminApplied));
    // A surface inside the new bounds replaces it, though it moves curvature further than the new bounds allow.
    let flat = AdminCommand::SetOptionSurface(SurfaceChange {
        underlying: BTC,
        expiry: when,
        level: f("0.6"),
        skew: f("0"),
        curvature: f("0"),
    });
    assert_eq!(h.operate(flat).last(), Some(&Event::AdminApplied));
}
