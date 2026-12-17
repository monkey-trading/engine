//! The session's `V97` part: guaranteed stops, while votes govern. Votes name a total cap in the parameters
//! and BTC's guaranteed-stop spec, and a third activates the version, which takes the spec as BTC's launch
//! spec. A buy naming a guaranteed stop, signed under `OrderWithGuaranteedStop`, leaves a long holding its
//! premium back from free margin; a guaranteed stop inside the minimum distance and one on a limit order are
//! refused. A price gaps through the stop, which fills the whole long at its level, with no spread, and
//! charges the premium; the shortfall against the closing price is the house's. A passed vote moves BTC's
//! premium within its launch value to twice it, and one past twice it is refused.
//!
//! The session ends frozen, as `V93`'s does, for the carried log's source.

use engine_core::Fixed;
use engine_core::command::{AdminCommand, Command, OrderKind};
use engine_core::event::{Event, Reject};
use engine_core::governance::VotedChange;
use engine_core::guaranteed_stop::GuaranteedStopSpec;
use engine_core::levels::PositionLevels;
use engine_core::market::MarketSpec;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::params::ProtocolParams;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;

use crate::common::close_spread::{attest, fund};
use crate::common::events::fills;
use crate::common::levels::order_with;
use crate::common::{BTC, Client, Harness};
use crate::v81::{applied, scheduled};

/// The seed of the key this part trades through.
const CLIENT_SEED: u8 = 0x97;
/// BTC's spec: a 2 bp premium, a 100 bp minimum distance, a 5% gap budget and a cap of 5% of its house cap.
const SPEC: GuaranteedStopSpec = GuaranteedStopSpec {
    premium_tenth_bps: 20,
    min_distance_bps: 100,
    gap_budget_bps: 500,
    cap_bps: 500,
    max_distance_bps: None,
    stress_multiples: None,
    premium_slope_milli: None,
};

/// Takes the cap and the spec up by vote and activates the version; then the stop, its refusals, its fill
/// through a gap and the votes above.
pub(crate) fn session(h: &mut Harness) {
    let baseline = h.engine.baseline_params().expect("set");
    let cap = AdminCommand::SetParams(ProtocolParams { guaranteed_stop_total_cap_bps: 1_000, ..baseline });
    let listing = AdminCommand::UpsertMarket(spec_of(h, SPEC));
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V97 };
    for (proposal, command) in [(910, &cap), (911, &listing), (912, &activation)] {
        scheduled(h, proposal, command);
    }
    h.advance(NOTICE_MS);
    for (proposal, command) in [(910, cap), (911, listing), (912, activation)] {
        applied(h, proposal, command);
    }
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V97);
    assert_eq!(h.engine.operator_bounds().launch_bands[&BTC].guaranteed_stop, Some(SPEC));
    // An activation leaves the rollovers its notice spanned to the next command.
    h.cmd(Command::Tick);
    let start = h.engine.markets()[&BTC].mark.expect("BTC has traded");
    h.price(BTC, &start.to_string());

    let client = Client { expires_at: h.ts + 60_000, ..Client::new(CLIENT_SEED) };
    attest(h, &client);
    fund(h, &client, "1000000");
    let stop = away(start, -200);
    let flagged = PositionLevels {
        take_profit: None,
        stop_loss: Some(stop),
        trail: None,
        guaranteed: true,
        premium_tenth_bps: None,
        sequence: None,
    };

    // A guaranteed stop inside the minimum distance and one on a limit order are refused.
    let near = PositionLevels { stop_loss: Some(away(start, -80)), ..flagged };
    let events = order_with(h, &client, BTC, Side::Buy, "0.1", market(start), false, near);
    assert!(matches!(refusal(&events), Reject::GuaranteedStopTooClose { .. }), "{events:?}");
    let limit = OrderKind::Limit { price: away(start, -100) };
    let events = order_with(h, &client, BTC, Side::Buy, "0.1", limit, false, flagged);
    assert!(matches!(refusal(&events), Reject::GuaranteedStopUnavailable { .. }), "{events:?}");

    // A buy naming one: the long takes it and its premium is held back from free margin.
    let before = h.engine.margin_standing(client.account).expect("funded").initial_margin;
    let events = order_with(h, &client, BTC, Side::Buy, "0.1", market(start), false, flagged);
    assert!(events.iter().any(|event| matches!(event, Event::OrderAccepted { .. })), "{events:?}");
    assert_eq!(h.engine.accounts()[&client.account].levels.get(&BTC), Some(&flagged));
    let held = h.engine.margin_standing(client.account).expect("funded").initial_margin;
    assert!(held > before);
    assert!(h.engine.guaranteed_notional_matches());

    // A price gapping through the stop fills the long at its level, and the premium comes off its balance.
    let events = h.price(BTC, &away(start, -400).to_string());
    let fill = fills(&events).into_iter().find(|fill| fill.account == client.account).expect("the stop fills");
    assert_eq!((fill.price, fill.spread_bps, fill.position), (stop, 0, Fixed::ZERO), "{events:?}");
    assert!(events.iter().any(|event| matches!(event, Event::GuaranteedStopFilled(_))), "{events:?}");
    assert_eq!(h.engine.markets()[&BTC].guaranteed_notional, Fixed::ZERO);

    // A vote moves BTC's premium up to twice its launch value, and one past it is refused.
    let (wider, too_wide) = (
        spec_of(h, premium(SPEC, 2 * SPEC.premium_tenth_bps)),
        spec_of(h, premium(SPEC, 2 * SPEC.premium_tenth_bps + 1)),
    );
    let (raise, refuse) = (AdminCommand::UpsertMarket(wider), AdminCommand::UpsertMarket(too_wide));
    scheduled(h, 913, &refuse);
    scheduled(h, 914, &raise);
    h.advance(NOTICE_MS);
    let events = h.cmd(Command::ApplyProposal(Box::new(VotedChange { proposal: 913, command: refuse })));
    assert!(matches!(events.last(), Some(Event::AdminRejected { .. })), "{events:?}");
    applied(h, 914, raise);
    assert_eq!(h.engine.markets()[&BTC].spec.guaranteed_stop.map(|spec| spec.premium_tenth_bps), Some(40));
    crate::v93::freeze(h);
}

/// `SPEC` with its premium at `tenth_bps`.
fn premium(spec: GuaranteedStopSpec, tenth_bps: i64) -> GuaranteedStopSpec {
    GuaranteedStopSpec { premium_tenth_bps: tenth_bps, ..spec }
}

/// BTC's listing as it stands, naming `spec`.
fn spec_of(h: &Harness, spec: GuaranteedStopSpec) -> MarketSpec {
    MarketSpec { guaranteed_stop: Some(spec), ..h.engine.markets()[&BTC].spec.clone() }
}

/// The reason `events` refuse the order.
fn refusal(events: &[Event]) -> &Reject {
    match events {
        [Event::OrderRejected { reason, .. }] => reason,
        other => panic!("not refused: {other:?}"),
    }
}

/// `price` moved `bps` either way.
fn away(price: Fixed, bps: i64) -> Fixed {
    price + price.mul_bps(bps)
}

/// A market order quoting `price`.
fn market(price: Fixed) -> OrderKind {
    OrderKind::Market { quoted: price, max_slippage_bps: None }
}
