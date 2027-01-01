//! Binary options from `V107`, through `Engine::apply`: the ladders the engine lists once an underlying has an index
//! and a volatility level, a contract bought and sold back at the quote, the caps, and settlement.

mod common;

use common::binaries::params;
use common::session_keys::funded_at;
use common::{BTC, Client, Harness};
use engine_core::Fixed;
use engine_core::binary::{BinaryParams, ExpiryKind, VolChange};
use engine_core::command::AdminCommand;
use engine_core::event::Event;
use engine_core::operator_bounds::{NOTICE_MS, ParamsNotice};
use engine_core::params::ProtocolParams;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::MarketId;

/// A level of 45 vol points, in bps of one.
pub const LEVEL: i64 = 4500;

/// The access-screened setup at the latest version (client 1 holding 100000, BTC priced at 100000) with the parameters
/// naming binaries as they are after launch: by a notice of seven days, then applied.
pub fn launched(binaries: BinaryParams) -> (Harness, Client) {
    launched_at(ProtocolVersion::LATEST, binaries)
}

/// `launched` at `version`.
pub fn launched_at(version: ProtocolVersion, binaries: BinaryParams) -> (Harness, Client) {
    let (mut h, client, _) = funded_at(version);
    let at = h.ts + NOTICE_MS;
    h.operator_admin(AdminCommand::AnnounceParams(ParamsNotice {
        binaries: Some(Box::new(binaries.clone())),
        effective_at: at,
        ..ParamsNotice::default()
    }));
    h.advance_to(at);
    let named = ProtocolParams { binaries: Some(binaries).into(), ..h.engine.params().unwrap().clone() };
    h.operator_admin(AdminCommand::SetParams(named));
    h.price(BTC, "100000");
    (h, client)
}

/// Sets BTC's volatility level, which lists the ladders.
pub fn set_level(h: &mut Harness, level_bps: i64) -> Vec<Event> {
    h.operate(AdminCommand::SetBinaryVol(VolChange { underlying: BTC, level_bps }))
}

/// The ids of the binary markets of `kind`, ascending by strike.
pub fn ladder(h: &Harness, kind: ExpiryKind) -> Vec<MarketId> {
    let mut found: Vec<(Fixed, MarketId)> = h
        .engine
        .markets()
        .values()
        .filter_map(|m| m.spec.binary.as_ref().filter(|b| b.kind == kind).map(|b| (b.strike, m.spec.id)))
        .collect();
    found.sort();
    found.into_iter().map(|(_, id)| id).collect()
}

#[test]
fn the_engine_lists_a_daily_and_a_weekly_ladder_once_a_level_is_set() {
    let (mut h, _) = launched(params());
    assert!(ladder(&h, ExpiryKind::Daily).is_empty(), "nothing lists before a level is set");
    let events = set_level(&mut h, LEVEL);
    assert_eq!(events.first(), Some(&Event::AdminApplied));
    let daily = ladder(&h, ExpiryKind::Daily);
    let weekly = ladder(&h, ExpiryKind::Weekly);
    assert!(daily.len() > 5 && weekly.len() > 5, "{} dailies, {} weeklies", daily.len(), weekly.len());
    let first = &h.engine.markets()[&daily[0]];
    assert!(!first.open, "a binary is never open to CFD trading");
    assert!(first.mark.is_some(), "its mark is the yes mid");
}

#[path = "binaries/bounds.rs"]
mod bounds;
#[path = "binaries/caps.rs"]
mod caps;
#[path = "binaries/exit.rs"]
mod exit;
#[path = "binaries/hardening.rs"]
mod hardening;
#[path = "binaries/holders.rs"]
mod holders;
#[path = "binaries/listing.rs"]
mod listing;
#[path = "binaries/lodged.rs"]
mod lodged;
#[path = "binaries/marks.rs"]
mod marks;
#[path = "binaries/micro_steps.rs"]
mod micro_steps;
#[path = "binaries/notices.rs"]
mod notices;
#[path = "binaries/ranges.rs"]
mod ranges;
#[path = "binaries/settlement.rs"]
mod settlement;
#[path = "binaries/split.rs"]
mod split;
#[path = "binaries/trading.rs"]
mod trading;
#[path = "binaries/witnessed.rs"]
mod witnessed;
