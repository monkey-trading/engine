//! The operator's bounds on `V106`'s margin discounts, through `Engine::apply`: a table keeps each tier's
//! discount at or below launch's, at most the engine's maximum, zero at tier 0 and never falling with the tier,
//! and moves only as a seven-day notice names it. Before `V106` a table may name none. A voted table is held to
//! the same (`parameter_votes/volume_tiers.rs`).

mod common;

use common::Harness;
use common::spreads::{applied, refused};
use common::weekend::{genesis_with_tiers, globex};
use engine_core::command::AdminCommand;
use engine_core::operator_bounds::{NOTICE_MS, ParamsNotice};
use engine_core::params::ProtocolParams;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Millis;
use engine_core::volume_tier::{VolumeTier, launch_volume_tiers};

const V103: ProtocolVersion = ProtocolVersion::V103;
const V106: ProtocolVersion = ProtocolVersion::V106;
const LAUNCH: [i64; 4] = [0, 1_000, 2_000, 3_000];

#[test]
fn a_table_naming_a_discount_above_launch_is_refused() {
    let mut h = launched();
    let in_force = h.engine.params().unwrap().volume_tiers.clone();
    let due = h.ts + NOTICE_MS;
    let cases: [(Change, &str); 3] = [
        (
            |tiers| tiers[3].margin_discount_bps = 3_001,
            "volume tier 3's margin_discount_bps 3001 is above its launch value 3000",
        ),
        (
            |tiers| tiers[1].margin_discount_bps = 1_001,
            "volume tier 1's margin_discount_bps 1001 is above its launch value 1000",
        ),
        (|tiers| tiers[0].margin_discount_bps = 1, "margin_discount_bps must be in 0..=5000, zero at tier 0"),
    ];
    for (change, reason) in cases {
        let mut tiers = in_force.clone();
        change(&mut tiers);
        let refusal = refused(&h.operate(notice(tiers, due))).to_owned();
        assert!(refusal.contains(reason), "{reason}: {refusal}");
    }
}

#[test]
fn a_table_whose_discounts_fall_with_the_tier_or_leave_their_range_is_refused() {
    let mut h = launched();
    let in_force = h.engine.params().unwrap().volume_tiers.clone();
    let due = h.ts + NOTICE_MS;
    let reason = "margin_discount_bps must be in 0..=5000, zero at tier 0, and never fall with the tier";
    // Lowering tier 3's discount below tier 2's would make the higher tier open at less than the lower; a
    // negative one, or one past the engine's maximum, is outside its range whatever the launch table says.
    let cases: [Change; 3] = [
        |tiers| tiers[3].margin_discount_bps = 500,
        |tiers| tiers[1].margin_discount_bps = -1,
        |tiers| tiers[3].margin_discount_bps = 5_001,
    ];
    for change in cases {
        let mut tiers = in_force.clone();
        change(&mut tiers);
        let refusal = refused(&h.operate(notice(tiers, due))).to_owned();
        assert!(refusal.contains(reason), "{refusal}");
    }
}

#[test]
fn a_smaller_discount_is_noticed_and_applies_from_its_time_and_the_launch_table_keeps_launchs() {
    let mut h = launched();
    let in_force = h.engine.params().unwrap().volume_tiers.clone();
    let column = |tiers: &[VolumeTier]| tiers.iter().map(|tier| tier.margin_discount_bps).collect::<Vec<_>>();
    assert_eq!(column(&in_force), LAUNCH);
    let mut lower = in_force;
    lower.iter_mut().zip([0, 500, 500, 1_500]).for_each(|(tier, bps)| tier.margin_discount_bps = bps);
    let set = AdminCommand::SetParams(params(&h, lower.clone()));
    assert!(refused(&h.operate(set.clone())).contains("needs a notice of at least seven days"));
    let due = h.ts + NOTICE_MS;
    assert!(applied(&h.operate(notice(lower.clone(), due))));
    h.advance_to(due);
    assert!(applied(&h.operate(set)));
    assert_eq!(column(&h.engine.params().unwrap().volume_tiers), [0, 500, 500, 1_500]);
    // The launch table keeps launch's, so the table cannot rise back above them.
    let launch = h.engine.operator_bounds().launch_volume_tiers.clone().unwrap();
    assert_eq!(column(&launch), LAUNCH);
    let mut raised = lower;
    raised[3].margin_discount_bps = 3_001;
    let refusal = refused(&h.operate(notice(raised, h.ts + NOTICE_MS))).to_owned();
    assert!(refusal.contains("margin_discount_bps 3001 is above its launch value 3000"), "{refusal}");
}

#[test]
fn a_discount_is_allowed_up_to_its_maximum_and_never_refused_for_the_close_out_level() {
    let h = launched();
    let mut tiers = h.engine.params().unwrap().volume_tiers.clone();
    tiers[3].margin_discount_bps = 5_000;
    assert!(engine_core::volume_tier::validate_volume_tiers(&tiers).is_ok());
    // A close-out level above the complement of a tier's discount is not refused at parameters, so the fast path can
    // raise it in a crash: the discount in force is capped where it is read (`margin_discount.rs`).
    let in_force = h.engine.params().unwrap().clone();
    assert!(ProtocolParams { closeout_level_bps: 9_000, ..in_force }.validate_for(V106).is_ok());
}

#[test]
fn before_v106_a_table_naming_a_discount_is_refused_whether_noticed_or_set() {
    let mut h = genesis_with_tiers(V103, globex(vec![]), 0, 0, launch_volume_tiers());
    let reason = "a tier margin discount needs protocol V106";
    let mut named = h.engine.params().unwrap().volume_tiers.clone();
    named[3].margin_discount_bps = 3_000;
    assert!(refused(&h.operate(notice(named.clone(), h.ts + NOTICE_MS))).contains(reason));
    assert!(refused(&h.operate(AdminCommand::SetParams(params(&h, named)))).contains(reason));
}

// ── Helpers ──

/// An edit of a tier table.
type Change = fn(&mut Vec<VolumeTier>);

/// A `V106` log whose genesis names discounts of `LAUNCH`, which it records as the launch table.
fn launched() -> Harness {
    let tiers = launch_volume_tiers()
        .into_iter()
        .zip(LAUNCH)
        .map(|(tier, margin_discount_bps)| VolumeTier { margin_discount_bps, ..tier })
        .collect();
    genesis_with_tiers(V106, globex(vec![]), 0, 0, tiers)
}

/// The parameters in force with `volume_tiers`.
fn params(h: &Harness, volume_tiers: Vec<VolumeTier>) -> ProtocolParams {
    ProtocolParams { volume_tiers, ..h.engine.params().unwrap().clone() }
}

/// A notice of `volume_tiers` from `effective_at`.
fn notice(volume_tiers: Vec<VolumeTier>, effective_at: Millis) -> AdminCommand {
    AdminCommand::AnnounceParams(ParamsNotice {
        profit_fee_bps: None,
        closeout_level_bps: None,
        stress: None,
        score_tiers: None,
        profit_fee_curve: None,
        volume_tiers: Some(volume_tiers),
        rollover: None,
        corporate_bounds: None,
        portfolio_grid: None,
        options: None,
        binaries: None,
        pre_open: None,
        effective_at,
    })
}
