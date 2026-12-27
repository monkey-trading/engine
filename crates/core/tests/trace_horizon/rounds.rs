//! Level rounds that stress moves begin again, counted against the bound's charge for them. Each long but the last
//! that a price's stops close takes BTC-USD a stress level down, and with no cooldown each round begins again over the
//! candidates left after each such fill. The same book with a cooldown holds the level and takes and visits each
//! candidate once. The lower half of the holders by account hold ordinary stops, which the guarantees round visits and
//! passes over before each guaranteed stop above them fires. So the two counts differ by exactly one unit for each
//! candidate a restarted round takes again and one for each it visits again, the take and the visit the bound charges
//! (`UNITS_PER_ROUND_CANDIDATE`). A round that took or visited a candidate in more units would fail here.

use engine_core::Fixed;
use engine_core::access::AccessPolicy;
use engine_core::auth::ClientAuth;
use engine_core::command::{AdminCommand, Command, Sequenced};
use engine_core::event::Event;
use engine_core::params::{ProtocolParams, StressLevel, StressTrigger};
use engine_core::protocol::ProtocolVersion;
use engine_core::session::Schedule;
use engine_core::types::{AssetClass, Side};

use crate::common::close_spread::{attest, ceilings, fund, source_key, trade};
use crate::common::guaranteed::{SPEC, TOTAL_CAP_BPS};
use crate::common::levels::{guaranteed, levels, set};
use crate::common::session_keys::HOUR_MS;
use crate::common::{BTC, CHAIN_ID, Client, Harness, VAULT, market, params};
use crate::support::price_command;

/// The clients each holding an eighth of BTC-USD's cap long, with a stop loss the falling price reaches: the lower half
/// by account an ordinary stop, the upper half a guaranteed one.
const HOLDERS: u8 = 8;
/// The use of the cap, in bps, that raises the market to each level from 1 up: each between two holders' worth.
const THRESHOLDS: [i64; 7] = [1_700, 2_900, 4_100, 5_300, 6_500, 7_700, 8_900];
/// The units a round takes to take a candidate and to visit it, which the bound charges together.
const TAKE_UNITS: u64 = 1;
const VISIT_UNITS: u64 = 1;

#[test]
fn rounds_stress_moves_begin_again_take_and_visit_each_candidate_again_in_one_unit_each() {
    let (restarting, price) = book(0);
    let (held, _) = book(1_000_000_000);
    let (restarting_units, held_units) = (restarting.engine.count_units(&price), held.engine.count_units(&price));
    for (book, units) in [(&restarting, restarting_units), (&held, held_units)] {
        let bound = book.engine.trace_bound_at_own_size(&price);
        assert!(units <= bound, "{units} units past the bound of {bound}");
    }
    let moves = |mut book: Harness| {
        let events = book.engine.apply(&price).expect("in sequence");
        let fired = events.iter().filter(|e| matches!(e, Event::PositionLevelTriggered { .. })).count();
        assert_eq!(fired, usize::from(HOLDERS), "{events:?}");
        events.iter().filter(|e| matches!(e, Event::StressChanged { .. })).count()
    };
    // With no cooldown each fill but the last takes the market a level down: four guaranteed stops in the guarantees
    // round, then three of the four ordinary ones in the round after it.
    assert_eq!((moves(restarting), moves(held)), (7, 0));
    // The guarantees round begins again after each guaranteed stop's fill, taking 7 + 6 + 5 + 4 candidates again and
    // passing over the four ordinary stops again each time; the next round takes 3 + 2 + 1 again.
    let (guaranteed, ordinary) = (u64::from(HOLDERS) / 2, u64::from(HOLDERS) / 2);
    let taken_again = (ordinary..u64::from(HOLDERS)).sum::<u64>() + (1..ordinary).sum::<u64>();
    let visited_again = ordinary * guaranteed;
    let expected = taken_again * TAKE_UNITS + visited_again * VISIT_UNITS;
    assert_eq!(restarting_units - held_units, expected, "{restarting_units} against {held_units}");
}

/// The `V97` guaranteed-stop harness with BTC-USD's stress levels stepping up about an eighth of its cap's use at a
/// time, under a cooldown of `cooldown_ms`: `HOLDERS` clients each long about an eighth of the cap with a stop loss at
/// 98,800, the lower half by account ordinary and the upper half guaranteed, and a price at 98,000 that reaches every
/// stop.
fn book(cooldown_ms: i64) -> (Harness, Sequenced) {
    let mut h = Harness::v8(ClientAuth::Eip712 { chain_id: CHAIN_ID, vault: VAULT });
    h.cmd(Command::Admin(AdminCommand::SetCloseSpreadCeilings { ceilings: ceilings() }));
    h.admin(AdminCommand::SetAccessPolicy(AccessPolicy { source: source_key(), max_age_ms: 10 * HOUR_MS }));
    h.operator_admin(AdminCommand::SetParams(stepped(cooldown_ms)));
    let mut btc = market(BTC, "BTC-USD", AssetClass::Crypto, Schedule::AlwaysOpen, 1_000);
    btc.guaranteed_stop = Some(SPEC);
    h.operator_admin(AdminCommand::UpsertMarket(btc));
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V97 });
    h.price(BTC, "100000");
    // Each holder's long is just under an eighth of the cap at 98,000, in hundredths of a coin.
    let spec = &h.engine.markets()[&BTC].spec;
    let cap = h.engine.house_nav().mul_bps(spec.house_cap_bps).max(spec.house_cap_floor);
    let hundredths = cap.mul_bps(1_188).div_int(980).to_string();
    let hundredths: i64 = hundredths.split('.').next().expect("a number").parse().expect("hundredths of a coin");
    let qty = Fixed::from_int(hundredths).div_int(100).to_string();
    let cash = Fixed::from_int(hundredths * 1_000).to_string();
    let mut holders: Vec<Client> = (1..=HOLDERS).map(Client::new).collect();
    holders.sort_by_key(|holder| holder.account);
    for holder in &holders {
        attest(&mut h, holder);
        fund(&mut h, holder, &cash);
        trade(&mut h, holder, BTC, Side::Buy, &qty, "100000");
    }
    h.advance(1_000);
    h.price(BTC, "100000");
    assert_eq!(h.engine.markets()[&BTC].stress.level, THRESHOLDS.len(), "the longs take the market to its top level");
    for (index, holder) in holders.iter().enumerate() {
        let stop = if index < holders.len() / 2 { levels(None, Some("98800")) } else { guaranteed("98800") };
        let events = set(&mut h, holder, BTC, stop);
        assert!(events.iter().any(|e| matches!(e, Event::PositionLevelsSet { .. })), "{events:?}");
    }
    h.advance(1_000);
    let price = price_command(&h, BTC, "98000");
    (h, price)
}

/// The harness's parameters with a level for each of `THRESHOLDS` and the guaranteed stops' total cap, every level
/// pricing as the normal one, under a cooldown of `cooldown_ms`.
fn stepped(cooldown_ms: i64) -> ProtocolParams {
    let mut parameters = params();
    parameters.stress_cooldown_ms = cooldown_ms;
    parameters.guaranteed_stop_total_cap_bps = TOTAL_CAP_BPS;
    let normal = StressLevel { trigger: None, ..parameters.stress_levels[0].clone() };
    let raised = THRESHOLDS.iter().map(|bps| StressLevel {
        trigger: Some(StressTrigger { utilisation_bps: Some(*bps), ..StressTrigger::default() }),
        ..normal.clone()
    });
    parameters.stress_levels = std::iter::once(normal.clone()).chain(raised).collect();
    parameters
}
