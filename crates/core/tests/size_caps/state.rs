//! From `V114` the binary parameters name only listed markets, binary state is kept for at most `MAX_UNDERLYINGS`
//! underlyings, those the parameters name and those of the series listed, and an underlying's volatility level goes
//! once neither names it, each change keeping the root a tree built afresh takes; and at most
//! `MAX_SHORT_NOTICE_DIVIDENDS` short-notice dividends go ex from seven days ago on.

use engine_core::Fixed;
use engine_core::binary::{BinaryParams, BinaryUnderlying, MAX_UNDERLYINGS, VolChange};
use engine_core::bounds::MAX_SHORT_NOTICE_DIVIDENDS;
use engine_core::command::AdminCommand;
use engine_core::corporate::{Adjustment, CorporateAction};
use engine_core::event::Event;
use engine_core::operator_bounds::{NOTICE_MS, ParamsNotice};
use engine_core::params::ProtocolParams;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{MarketId, Millis};
use serde_json::{Value, json};

use super::{harness, v54_params};
use crate::common::binaries::params;
use crate::common::weekend::{genesis_at, genesis_listing, globex};
use crate::common::{AAPL, BTC, ETH, Harness, f, ny};

#[test]
fn binary_parameters_naming_a_market_not_listed_are_refused() {
    let mut h = harness(ProtocolVersion::LATEST);
    let mut binaries = params();
    binaries.underlyings[1].market = 900;
    let reason = "binary parameters name market 900, which is not listed".to_owned();
    assert_eq!(name(&mut h, binaries).last(), Some(&Event::AdminRejected { reason }));
    assert!(h.engine.params().unwrap().binaries.is_none());
}

#[test]
fn an_underlying_s_volatility_level_goes_once_nothing_names_it() {
    let mut h = harness(ProtocolVersion::LATEST);
    h.fresh_roots = true;
    assert_eq!(name(&mut h, params()).last(), Some(&Event::AdminApplied));
    // ETH has no index, so its level lists no ladder.
    assert_eq!(set_level(&mut h, ETH), [Event::AdminApplied]);
    assert_eq!(h.engine.binary_vol_markets().collect::<Vec<_>>(), [ETH]);
    assert_eq!(name(&mut h, only(&[BTC])).last(), Some(&Event::AdminApplied));
    assert_eq!(h.engine.binary_vol_markets().count(), 0);
}

#[test]
fn binary_state_is_kept_for_at_most_its_cap_of_underlyings() {
    let others: Vec<MarketId> = (1_000..).take(MAX_UNDERLYINGS).collect();
    let tiers = ProtocolParams { volume_tiers: engine_core::volume_tier::launch_volume_tiers(), ..v54_params() };
    let mut h = genesis_listing(ProtocolVersion::LATEST, globex(vec![]), (0, 0), tiers, &others);
    // Each underlying's launch terms and each frozen model have leaves of their own, kept as a rebuild keeps them.
    h.fresh_roots = true;
    assert_eq!(name(&mut h, only(&[BTC])).last(), Some(&Event::AdminApplied));
    // The notices of sixteen other underlyings, and of fifteen of them with BTC, before BTC's series list.
    let at = h.ts + NOTICE_MS;
    let sixteen = BinaryParams { underlyings: others.iter().map(|id| terms(*id)).collect(), ..params() };
    let with_btc =
        BinaryParams { underlyings: [BTC].iter().chain(&others[1..]).map(|id| terms(*id)).collect(), ..params() };
    h.price(BTC, "100000");
    assert!(set_level(&mut h, BTC).contains(&Event::AdminApplied));
    assert!(h.engine.markets().values().any(|market| market.spec.binary.is_some()), "BTC's ladders list");
    let reason = format!("binary state is kept for at most {MAX_UNDERLYINGS} underlyings");
    assert_eq!(noticed(&mut h, sixteen, at).last(), Some(&Event::AdminRejected { reason }));
    assert_eq!(noticed(&mut h, with_btc, at + NOTICE_MS).last(), Some(&Event::AdminApplied));
}

#[test]
fn a_short_notice_dividend_past_the_cap_is_refused_naming_it() {
    let mut h = genesis_at(ProtocolVersion::LATEST, globex(vec![]), 0, 0);
    h.price(AAPL, "200");
    // A twentieth of a basis point of the mark, scheduled the day before its previous close.
    let dividend = CorporateAction {
        id: "past".into(),
        market: AAPL,
        previous_close: ny(2026, 10, 21, 16, 0),
        ex_open: ny(2026, 10, 22, 9, 30),
        adjustment: Adjustment::Dividend { gross_per_unit: f("0.001"), withholding_rate: Fixed::ZERO },
    };
    // The cap's worth already kept, each on a market boundary of its own, which no schedule here could reach.
    let kept = |ex_open: Millis| json!({ "market": AAPL, "ex_open": ex_open, "share": "0.000001" });
    let held: Vec<Value> = (0..MAX_SHORT_NOTICE_DIVIDENDS as i64).map(|n| kept(dividend.ex_open + n)).collect();
    let mut state = serde_json::to_value(&h.engine).expect("the engine encodes");
    state["operator_bounds"]["capped_dividends"] = Value::Array(held);
    h.engine = serde_json::from_value(state).expect("and decodes");
    let reason = format!("at most {MAX_SHORT_NOTICE_DIVIDENDS} short-notice dividends go ex from seven days ago on");
    let past = h.operate(AdminCommand::ScheduleCorporateAction(dividend.clone()));
    assert_eq!(past.last(), Some(&Event::AdminRejected { reason }));
    // One kept goes ex more than seven days before now, and the next applies.
    let mut state = serde_json::to_value(&h.engine).expect("the engine encodes");
    state["operator_bounds"]["capped_dividends"][0]["ex_open"] = json!(h.ts - NOTICE_MS);
    h.engine = serde_json::from_value(state).expect("and decodes");
    let applied = h.operate(AdminCommand::ScheduleCorporateAction(dividend));
    assert_eq!(applied.last(), Some(&Event::AdminApplied));
    assert_eq!(h.engine.operator_bounds().capped_dividends.len(), MAX_SHORT_NOTICE_DIVIDENDS);
}

// ── Helpers ──

/// BTC's terms from the launch parameters, for `market`.
fn terms(market: MarketId) -> BinaryUnderlying {
    let btc = params().underlyings.into_iter().find(|terms| terms.market == BTC).expect("the parameters name BTC");
    BinaryUnderlying { market, ..btc }
}

/// The launch parameters naming only `markets`, each with BTC's terms.
fn only(markets: &[MarketId]) -> BinaryParams {
    BinaryParams { underlyings: markets.iter().map(|id| terms(*id)).collect(), ..params() }
}

/// Sets `underlying`'s volatility level at 45 vol points.
fn set_level(h: &mut Harness, underlying: MarketId) -> Vec<Event> {
    h.operate(AdminCommand::SetBinaryVol(VolChange { underlying, level_bps: 4500 }))
}

/// Names `binaries` in the parameters after a notice of seven days, returning what the parameters' change gave.
fn name(h: &mut Harness, binaries: BinaryParams) -> Vec<Event> {
    let at = h.ts + NOTICE_MS;
    noticed(h, binaries, at)
}

/// Gives notice of `binaries` taking effect at `at` and names them in the parameters then.
fn noticed(h: &mut Harness, binaries: BinaryParams, at: Millis) -> Vec<Event> {
    let notice =
        ParamsNotice { binaries: Some(Box::new(binaries.clone())), effective_at: at, ..ParamsNotice::default() };
    h.operator_admin(AdminCommand::AnnounceParams(notice));
    h.advance_to(at);
    let named = ProtocolParams { binaries: Some(binaries).into(), ..h.engine.params().unwrap().clone() };
    h.operate(AdminCommand::SetParams(named))
}
