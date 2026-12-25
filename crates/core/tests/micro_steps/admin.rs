//! The walks an admin command's action sets off, as micro-steps: new parameters' close-out check takes one account a
//! unit, so a unit of the walks reads no more the more accounts it closes out, and the command replays whole and unit
//! by unit to the same events, roots and entry digests.

use engine_core::command::AdminCommand;
use engine_core::event::Event;
use engine_core::machine::Phase;
use engine_core::operator_bounds::{NOTICE_MS, ParamsNotice};
use engine_core::params::ProtocolParams;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;

use crate::common::BTC;
use crate::common::levels::{levels, open_with};
use crate::common::micro::{Stepped, replay_both_ways};
use crate::common::toxicity::v54_params;
use crate::common::weekend::{client, genesis_with, globex};

#[test]
fn a_raised_close_out_level_closes_out_one_position_a_unit_whatever_the_holders() {
    let (few, few_closed) = raised_level(3);
    let (many, many_closed) = raised_level(12);
    assert_eq!((few_closed, many_closed), (3, 12));
    assert!(many.units > few.units, "{} units against {}", many.units, few.units);
    assert_eq!(walks_read(&few), walks_read(&many), "a unit's reads grow with the accounts closed out");
}

/// The most entries a unit of the parameters' walks read: every dispatch unit but the first, whose action also clamps
/// every account's toxicity history (#2005).
fn walks_read(stepped: &Stepped) -> u64 {
    let dispatch = stepped.phases.iter().zip(&stepped.reads).filter(|(phase, _)| **phase == Phase::Dispatch);
    dispatch.skip(1).map(|(_, read)| *read).max().expect("the walks take units of their own")
}

/// `n` clients each long 0.15 BTC on 2000 of cash with BTC at 92000, between the close-out levels of 50% and 75% of
/// their requirement, then the level raised to 75% after its notice: the parameters' units, and how many accounts
/// they closed out.
fn raised_level(n: u8) -> (Stepped, usize) {
    let mut h = genesis_with(ProtocolVersion::LATEST, globex(vec![]), 750, 0, v54_params());
    h.price(BTC, "100000");
    for seed in 10..10 + n {
        let holder = client(&mut h, seed, "2000");
        let events = open_with(&mut h, &holder, BTC, Side::Buy, "0.15", "100000", levels(None, None));
        assert!(events.iter().any(|event| matches!(event, Event::Fill(_))), "{events:?}");
    }
    let effective_at = h.ts + NOTICE_MS;
    h.operator_admin(AdminCommand::AnnounceParams(ParamsNotice {
        profit_fee_bps: None,
        closeout_level_bps: Some(7_500),
        stress: None,
        profit_fee_curve: None,
        volume_tiers: None,
        rollover: None,
        corporate_bounds: None,
        portfolio_grid: None,
        options: None,
        binaries: None,
        pre_open: None,
        effective_at,
        score_tiers: None,
    }));
    h.advance(NOTICE_MS);
    let events = h.price(BTC, "92000");
    assert!(!events.iter().any(|event| matches!(event, Event::CloseOut { .. })), "{events:?}");
    let raised = ProtocolParams { closeout_level_bps: 7_500, ..h.engine.params().cloned().expect("set") };
    let events = h.operate(AdminCommand::SetParams(raised));
    assert_eq!(events.last(), Some(&Event::AdminApplied), "{events:?}");
    let closed = events.iter().filter(|event| matches!(event, Event::CloseOut { .. })).count();
    (replay_both_ways(&h.log).pop().expect("the parameters"), closed)
}
