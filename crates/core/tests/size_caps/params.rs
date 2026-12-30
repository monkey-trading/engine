//! The parameters' caps, set, announced and voted: parameters at every cap pass the caps (`check_bounds`), and any
//! past one is refused naming it, as is a listing notice past a listing's cap and a vote carrying either.

use engine_core::awards::{AwardApproval, MAX_ADVISORY_CHARS, Severity};
use engine_core::binary::{BinaryUnderlying, MAX_UNDERLYINGS};
use engine_core::bounds::{
    MAX_BINARY_EXPIRIES, MAX_GRID_GROUPS, MAX_GROUP_MEMBERS, MAX_GROUP_NAME_BYTES, MAX_HOUR_FACTORS, MAX_MARGIN_BANDS,
    MAX_STRESS_LEVELS, MAX_STRIKE_STEPS, MAX_SYMBOL_BYTES, MAX_TAIL_BANDS, MAX_TAIL_FLOORS, MAX_TOXICITY_TIERS,
    MAX_VOL_RATIOS,
};
use engine_core::command::AdminCommand;
use engine_core::event::Event;
use engine_core::holding_fee::{CurvePoint, MAX_CURVE_POINTS};
use engine_core::listing_bounds::ListingNotice;
use engine_core::market::{MarketSpec, Tier};
use engine_core::operator_bounds::{NOTICE_MS, ParamsNotice, StressSettings};
use engine_core::params::ProtocolParams;
use engine_core::portfolio::{GroupMember, OffsetGroup, PortfolioGrid};
use engine_core::protocol::ProtocolVersion;
use engine_core::types::AccountId;
use engine_core::volume_tier::{MAX_VOLUME_TIERS, launch_volume_tiers};

use crate::common::notes::{governed, pass};
use crate::common::{AAPL, BTC, f};
use crate::{harness, margin_bands};

#[test]
fn parameters_past_any_cap_are_refused_naming_it() {
    let mut h = harness(ProtocolVersion::LATEST);
    let params = h.engine.params().expect("genesis sets parameters").clone();
    for (past, reason) in past_caps(&params) {
        let events = h.operate(AdminCommand::SetParams(past));
        assert_eq!(events, [Event::AdminRejected { reason: reason.clone() }], "{reason}");
    }
}

#[test]
fn parameters_at_every_cap_pass_the_caps() {
    let h = harness(ProtocolVersion::LATEST);
    let params = h.engine.params().expect("genesis sets parameters").clone();
    assert_eq!(at_caps(&params).check_bounds(), Ok(()));
    for (past, reason) in past_caps(&params) {
        assert_eq!(past.check_bounds(), Err(reason));
    }
}

#[test]
fn a_notice_past_a_cap_is_refused_naming_it() {
    let mut h = harness(ProtocolVersion::LATEST);
    let effective_at = h.ts + NOTICE_MS;
    let listing = ListingNotice {
        margin_tiers: Some(margin_bands(MAX_MARGIN_BANDS + 1)),
        ..ListingNotice::markup(10, effective_at)
    };
    let events = h.operate(AdminCommand::AnnounceListing { market: AAPL, notice: listing });
    assert_eq!(events, [Event::AdminRejected { reason: format!("more than {MAX_MARGIN_BANDS} margin bands") }]);
    let levels = h.engine.params().expect("set").stress_levels.clone();
    let stress = StressSettings {
        levels: levels.iter().cycle().take(MAX_STRESS_LEVELS + 1).cloned().collect(),
        move_window_ms: 60_000,
        cooldown_ms: 0,
    };
    let notice = ParamsNotice { stress: Some(stress), ..notice(effective_at) };
    let events = h.operate(AdminCommand::AnnounceParams(notice));
    assert_eq!(events, [Event::AdminRejected { reason: format!("more than {MAX_STRESS_LEVELS} stress levels") }]);
}

#[test]
fn a_vote_past_a_cap_is_refused_naming_it() {
    let mut h = governed(ProtocolVersion::LATEST, "1000000");
    let btc = h.engine.markets()[&BTC].spec.clone();
    let listing = AdminCommand::UpsertMarket(MarketSpec { symbol: "S".repeat(MAX_SYMBOL_BYTES + 1), ..btc });
    let reason = format!("the symbol is over {MAX_SYMBOL_BYTES} bytes");
    assert_eq!(pass(&mut h, 1, false, &listing), [Event::ProposalRefused { proposal: 1, reason: reason.clone() }]);
    assert_eq!(pass(&mut h, 2, true, &listing), [Event::ProposalRefused { proposal: 2, reason }]);
    // Parameters a vote stores are held to every cap, those their validation holds them to included.
    let params = h.engine.params().expect("set").clone();
    let curved = AdminCommand::SetParams(ProtocolParams { profit_fee_curve: curve(MAX_CURVE_POINTS + 1), ..params });
    let reason = format!("more than {MAX_CURVE_POINTS} profit fee curve points");
    assert_eq!(pass(&mut h, 3, false, &curved), [Event::ProposalRefused { proposal: 3, reason }]);
    // So is an award's advisory id, which a refusal would otherwise name.
    let approval = AwardApproval {
        recipient: AccountId([0xaa; 20]),
        severity: Severity::Low,
        advisory: "A".repeat(MAX_ADVISORY_CHARS + 1),
        amount: Severity::Low.amount(),
    };
    let reason = format!("an award's advisory id is over {MAX_ADVISORY_CHARS} bytes");
    let award = AdminCommand::ApproveAward(approval);
    assert_eq!(pass(&mut h, 4, false, &award), [Event::ProposalRefused { proposal: 4, reason }]);
    assert!(h.engine.governance().pending.is_empty());
}

#[test]
fn a_restriction_merging_a_markets_bands_past_the_cap_is_refused_naming_it() {
    let mut h = governed(ProtocolVersion::LATEST, "1000000");
    let btc = h.engine.markets()[&BTC].spec.clone();
    let restrict = |edges: &[i64]| {
        let bounded = edges.iter().map(|edge| Tier { up_to: Some(f(&edge.to_string())), bps: 9_000 });
        let margin_tiers = bounded.chain([Tier { up_to: None, bps: 9_000 }]).collect();
        AdminCommand::UpsertMarket(MarketSpec { margin_tiers, ..btc.clone() })
    };
    // A restriction at the cap applies; another on an edge of its own would merge past it, as the stricter of two
    // tables keeps every edge of both.
    let at_cap: Vec<i64> = (1..MAX_MARGIN_BANDS as i64).collect();
    assert!(matches!(pass(&mut h, 1, true, &restrict(&at_cap))[..], [Event::RestrictionApplied { .. }]));
    let merged = h.engine.markets()[&BTC].spec.margin_tiers.clone();
    let reason = format!("more than {MAX_MARGIN_BANDS} margin bands");
    assert_eq!(pass(&mut h, 2, true, &restrict(&[100])), [Event::ProposalRefused { proposal: 2, reason }]);
    assert_eq!(h.engine.markets()[&BTC].spec.margin_tiers, merged);
}

// ── Helpers ──

/// `params` with every collection the parameters' caps bound at its cap.
fn at_caps(params: &ProtocolParams) -> ProtocolParams {
    let mut params = params.clone();
    params.stress_levels = params.stress_levels.iter().cycle().take(MAX_STRESS_LEVELS).cloned().collect();
    params.toxicity.score_tiers =
        params.toxicity.score_tiers.iter().cycle().take(MAX_TOXICITY_TIERS).cloned().collect();
    params.portfolio_grid = grid(MAX_GRID_GROUPS, MAX_GROUP_MEMBERS, MAX_GROUP_NAME_BYTES).into();
    let binaries = crate::common::binaries::params();
    let mut underlying = binaries.underlyings[0].clone();
    underlying.expiries = underlying.expiries.iter().cycle().take(MAX_BINARY_EXPIRIES).cloned().collect();
    underlying.tail_floors = underlying.tail_floors.iter().cycle().take(MAX_TAIL_FLOORS).cloned().collect();
    underlying.vol_ratio_by_life_bps = (0..MAX_VOL_RATIOS as i64).map(|n| (n + 1, 10_000)).collect();
    for floor in &mut underlying.tail_floors {
        floor.up_bps = (0..MAX_TAIL_BANDS as i64).map(|n| (n, 1)).collect();
        floor.down_bps = floor.up_bps.clone();
    }
    for expiry in &mut underlying.expiries {
        expiry.strike_steps_tenths = (1..=MAX_STRIKE_STEPS as i64).collect();
    }
    params.binaries = Some(engine_core::binary::BinaryParams { underlyings: vec![underlying], ..binaries }).into();
    params
}

/// `params` past each cap in turn, with the reason it is refused for.
fn past_caps(params: &ProtocolParams) -> Vec<(ProtocolParams, String)> {
    let base = at_caps(params);
    let changed = |change: &dyn Fn(&mut ProtocolParams)| {
        let mut past = base.clone();
        change(&mut past);
        past
    };
    let underlying = |change: &dyn Fn(&mut engine_core::binary::BinaryUnderlying)| {
        changed(&|p: &mut ProtocolParams| change(&mut p.binaries.as_mut().expect("named").underlyings[0]))
    };
    vec![
        (
            changed(&|p| p.stress_levels.push(p.stress_levels[0].clone())),
            format!("more than {MAX_STRESS_LEVELS} stress levels"),
        ),
        (
            changed(&|p| p.toxicity.score_tiers.push(p.toxicity.score_tiers[0].clone())),
            format!("more than {MAX_TOXICITY_TIERS} toxicity score tiers"),
        ),
        (
            changed(&|p| p.portfolio_grid = grid(MAX_GRID_GROUPS + 1, 1, 1).into()),
            format!("more than {MAX_GRID_GROUPS} offset groups"),
        ),
        (
            changed(&|p| p.portfolio_grid = grid(1, MAX_GROUP_MEMBERS + 1, 1).into()),
            format!("more than {MAX_GROUP_MEMBERS} members of an offset group"),
        ),
        (
            changed(&|p| p.portfolio_grid = grid(1, 1, MAX_GROUP_NAME_BYTES + 1).into()),
            format!("an offset group's name is over {MAX_GROUP_NAME_BYTES} bytes"),
        ),
        (
            underlying(&|u| u.expiries.push(u.expiries[0].clone())),
            format!("more than {MAX_BINARY_EXPIRIES} binary expiries"),
        ),
        (
            underlying(&|u| u.tail_floors.push(u.tail_floors[0].clone())),
            format!("more than {MAX_TAIL_FLOORS} tail floors"),
        ),
        (
            underlying(&|u| u.vol_ratio_by_life_bps.push((1_000, 10_000))),
            format!("more than {MAX_VOL_RATIOS} volatility ratios"),
        ),
        (
            underlying(&|u| u.tail_floors[0].up_bps.push((1_000, 1))),
            format!("more than {MAX_TAIL_BANDS} tail floor rows above the index"),
        ),
        (
            underlying(&|u| u.expiries[0].strike_steps_tenths.push(1_000)),
            format!("more than {MAX_STRIKE_STEPS} strike steps"),
        ),
        (
            underlying(&|u| u.hour_factor_bps.push(10_000)),
            format!("more than {MAX_HOUR_FACTORS} hourly volatility factors"),
        ),
        (
            changed(&|p| {
                let binaries = p.binaries.as_mut().expect("named");
                let terms = binaries.underlyings[0].clone();
                binaries.underlyings = (0..=MAX_UNDERLYINGS as u32)
                    .map(|n| BinaryUnderlying { market: 1_000 + n, ..terms.clone() })
                    .collect();
            }),
            format!("more than {MAX_UNDERLYINGS} binary underlyings"),
        ),
        (
            changed(&|p| {
                p.volume_tiers = launch_volume_tiers().into_iter().cycle().take(MAX_VOLUME_TIERS + 1).collect()
            }),
            format!("more than {MAX_VOLUME_TIERS} volume tiers"),
        ),
        (
            changed(&|p| p.profit_fee_curve = curve(MAX_CURVE_POINTS + 1)),
            format!("more than {MAX_CURVE_POINTS} profit fee curve points"),
        ),
    ]
}

/// A profit fee curve of `points` points.
fn curve(points: usize) -> Vec<CurvePoint> {
    (0..points as i64).map(|n| CurvePoint { hold_ms: 1_000 * (n + 1), fee_bps: 1_000 }).collect()
}

/// A grid of `groups` groups of `members` members each, named in `name_bytes` bytes.
fn grid(groups: usize, members: usize, name_bytes: usize) -> PortfolioGrid {
    let member = |market| GroupMember { market, loading: f("1"), residual_shock_bps: 100, max_residual_shock_bps: 200 };
    let group = |n: usize| OffsetGroup {
        name: format!("{n:G<name_bytes$}"),
        floor_share_bps: 1_000,
        max_floor_share_bps: 2_000,
        members: (0..members as u32).map(|m| member(1_000 + m)).collect(),
    };
    PortfolioGrid { groups: (0..groups).map(group).collect() }
}

/// A parameters notice naming nothing yet, from `effective_at`.
fn notice(effective_at: i64) -> ParamsNotice {
    ParamsNotice {
        profit_fee_bps: None,
        closeout_level_bps: None,
        stress: None,
        score_tiers: None,
        profit_fee_curve: None,
        volume_tiers: None,
        rollover: None,
        corporate_bounds: None,
        portfolio_grid: None,
        options: None,
        binaries: None,
        pre_open: None,
        effective_at,
    }
}
