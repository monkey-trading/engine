//! A listed binary and the ids the engine lists binaries at cannot be taken by another listing.

use super::hardening::rejected;
use super::trading::market_ready;
use super::*;
use engine_core::binary::BINARY_ID_BASE;
use engine_core::market::MarketSpec;

#[test]
fn a_binary_the_engine_listed_cannot_be_relisted_or_given_a_ceiling_and_an_unlisted_id_in_its_range_cannot_either() {
    let (mut h, _, market) = market_ready();
    let listed = h.engine.markets()[&market].spec.clone();
    // A listing of the id without its binary part, as an operator or a vote would send it.
    let as_cfd = MarketSpec { binary: None, ..listed.clone() };
    rejected(&h.operate(AdminCommand::UpsertMarket(as_cfd.clone())), "stays as it is");
    rejected(&h.operate(AdminCommand::RelistMarkets { specs: vec![as_cfd.clone()] }), "stays as it is");
    rejected(&h.operate(AdminCommand::UpsertMarket(listed)), "stays as it is");
    // No ceiling is adopted for it, which would open the door, nor for an id the engine may list at next.
    let ceiling = h.engine.close_spread_ceilings().expect("adopted")[&BTC];
    for id in [market, BINARY_ID_BASE + 10_000] {
        let adopt = AdminCommand::AdoptCloseSpreadCeiling {
            market: id,
            max_close_spread_bps: ceiling,
            effective_at: h.ts + NOTICE_MS,
            listing: Some(MarketSpec { id, ..as_cfd.clone() }),
        };
        rejected(&h.operate(adopt), "range the engine lists binaries at");
    }
    assert!(h.engine.markets()[&market].spec.binary.is_some());
}

#[test]
fn a_market_listed_before_the_version_in_the_engines_range_can_still_be_relisted() {
    let (mut h, _, _) = common::session_keys::funded_at(ProtocolVersion::V104);
    let old = MarketSpec { id: BINARY_ID_BASE, symbol: "OLD-BASE".into(), ..h.engine.markets()[&BTC].spec.clone() };
    let ceiling = h.engine.close_spread_ceilings().expect("adopted")[&BTC];
    h.operator_admin(AdminCommand::AdoptCloseSpreadCeiling {
        market: BINARY_ID_BASE,
        max_close_spread_bps: ceiling,
        effective_at: h.ts + NOTICE_MS,
        listing: Some(old.clone()),
    });
    h.advance(NOTICE_MS + 1);
    assert!(h.operate(AdminCommand::UpsertMarket(old.clone())).contains(&Event::AdminApplied));
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST });
    // Listing it again, as maintenance does, is not refused for the id; a new market in the range is.
    assert!(h.operate(AdminCommand::UpsertMarket(old.clone())).contains(&Event::AdminApplied));
    let new = MarketSpec { id: BINARY_ID_BASE + 1, symbol: "NEW".into(), ..old };
    rejected(&h.operate(AdminCommand::UpsertMarket(new)), "range the engine lists binaries at");
}
