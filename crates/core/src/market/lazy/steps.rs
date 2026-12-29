use std::collections::BTreeSet;

use super::DECODED;
use crate::binary::VolChange;
use crate::command::{AdminCommand, Command};
use crate::common::knock_out::{BEAR, BULL, FUT, ROLL_AFTER_MS, funded};
use crate::common::session_keys::funded_at;
use crate::common::witness::prove_log;
use crate::common::{BTC, Harness};
use crate::event::Event;
use crate::machine::Phase;
use crate::operator_bounds::{NOTICE_MS, ParamsNotice};
use crate::params::ProtocolParams;
use crate::protocol::ProtocolVersion;
use crate::types::MarketId;

#[test]
fn units_that_read_every_market_decode_only_the_specs_of_those_they_act_on() {
    // BTC with its bull and bear, a futures market that rolls on the `Tick` and its bull, and markets of no family.
    let (mut h, _) = funded();
    h.price(BTC, "100000");
    h.advance(ROLL_AFTER_MS + 3 * 86_400_000);
    assert!(h.engine.markets[&FUT].futures.is_some());
    let family: BTreeSet<MarketId> = [BTC, BULL, BEAR].into();
    every_unit_decodes_within(&mut h, &family);
}

#[test]
fn units_that_read_every_market_decode_no_binary_s_spec() {
    // BTC's daily and weekly ladders, whose marks every price of BTC moves.
    let (mut h, _, _) = funded_at(ProtocolVersion::LATEST);
    let binaries = crate::common::binaries::params();
    let at = h.ts + NOTICE_MS;
    let notice = ParamsNotice { binaries: Some(Box::new(binaries.clone())), effective_at: at, ..Default::default() };
    h.operator_admin(AdminCommand::AnnounceParams(notice));
    h.advance_to(at);
    let named = ProtocolParams { binaries: Some(binaries), ..h.engine.params().expect("parameters").clone() };
    h.operator_admin(AdminCommand::SetParams(named));
    h.price(BTC, "100000");
    let events = h.operate(AdminCommand::SetBinaryVol(VolChange { underlying: BTC, level_bps: 4_500 }));
    assert_eq!(events.first(), Some(&Event::AdminApplied));
    let strikes = h.engine.markets.values().filter(|market| market.spec.binary_underlying().is_some()).count();
    assert!(strikes > 10, "{strikes} strikes are listed");
    every_unit_decodes_within(&mut h, &[BTC].into());
}

/// Runs a `Tick` and a price of BTC on `h`, every unit from its witness, and checks what each decodes whole: no spec in
/// a unit that reads every market, but for those of `family`, the market priced and the markets the price moves with
/// it: the price keys their resting orders, the stress refresh's market unit reads its family's cap, and the binary
/// ladders' listing reads its underlying's terms.
fn every_unit_decodes_within(h: &mut Harness, family: &BTreeSet<MarketId>) {
    let (tick, price) = (h.log.len() as u64, h.log.len() as u64 + 1);
    h.cmd(Command::Tick);
    h.price(BTC, "100500");
    assert!(h.engine.markets.len() > family.len() + 1);
    let mut stress_units = 0;
    DECODED.with(|decoded| decoded.borrow_mut().clear());
    prove_log(&h.log, |unit| {
        let decoded: BTreeSet<MarketId> = DECODED.with(|decoded| decoded.take()).into_iter().collect();
        let (seq, phase) = (unit.input.sequenced().seq, unit.outcome.report.phase);
        if seq < tick {
            return;
        }
        match phase {
            Phase::Prices if seq == price => assert!(decoded.is_subset(family), "{decoded:?}"),
            // The ladders' listing reads each underlying's terms.
            Phase::Binaries => assert!(decoded.is_subset(family), "{seq}: {decoded:?}"),
            Phase::StressMarkets => {
                stress_units += 1;
                assert!(decoded.len() <= 1 && decoded.is_subset(family), "{seq}: {decoded:?}");
            }
            _ => assert!(decoded.is_empty(), "{seq} {phase:?} decodes {decoded:?}"),
        }
    });
    assert_eq!(stress_units, 2 * h.engine.markets.len(), "each command refreshes every market's stress");
}
