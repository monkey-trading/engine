//! The session's `V106` part: margin discounts. A vote activates the version, which leaves every tier's discount
//! at none, so launch's is none, and a voted table naming a discount for tier 1, and one naming one for tier 0,
//! are refused when they apply. Tier discounts that a genesis names, which launch records, are exercised by
//! `tests/margin_discount.rs` and the node's dev scenario.
//!
//! The session rests a one-cancels-other pair before the vote and keeps it, which the root binds and the state
//! the version activates over must hold (`tests/root_coverage.rs`). It ends frozen, as `V93`'s does, for the carried
//! log's source.

use engine_core::Fixed;
use engine_core::command::{AdminCommand, Command, OrderKind};
use engine_core::event::Event;
use engine_core::governance::VotedChange;
use engine_core::levels::{PositionLevels, Trail};
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;

use crate::common::close_spread::{attest, fund};
use crate::common::levels::order_with;
use crate::common::oco::{accepted, limit, oco, stop};
use crate::common::{BTC, Client, Harness};
use crate::v81::{applied, mark, scheduled};
use crate::v93::freeze;

/// The seed of the key this part rests its pair through.
const CLIENT_SEED: u8 = 0xd6;

/// This part's first proposal id; the two that follow use the next ids.
const PROPOSAL: u64 = 980;

/// Activates the version by vote, then the two refused tables.
pub(crate) fn session(h: &mut Harness) {
    settle(h);
    // A pair rests, a buy stop 1% above BTC and a buy limit 3% below it, before the version activates.
    let client = Client { expires_at: h.ts + 60_000, ..Client::new(CLIENT_SEED) };
    attest(h, &client);
    fund(h, &client, "100000");
    let now = mark(h, BTC);
    h.price(BTC, &now.to_string());
    let resting = [stop(1, BTC, Side::Buy, "0.1", &away(now, 100)), limit(2, BTC, Side::Buy, "0.1", &away(now, -300))];
    assert_eq!(accepted(&oco(h, &client, resting)).len(), 2);
    // A long trails 150 bps and a resting buy limit names the same trail, which the root binds with the record
    // prices they follow, which the parts before this one may not leave.
    let quoted = OrderKind::Market { quoted: now, max_slippage_bps: None };
    order_with(h, &client, BTC, Side::Buy, "0.1", quoted, false, trail(150));
    let limit = OrderKind::Limit { price: now + now.mul_bps(-300) };
    let events = order_with(h, &client, BTC, Side::Buy, "0.1", limit, false, trail(150));
    assert!(events.iter().any(|event| matches!(event, Event::OrderAccepted { .. })), "{events:?}");
    assert!(h.engine.markets()[&BTC].trail_peaks.held() >= 1);
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V106 };
    scheduled(h, PROPOSAL, &activation);
    h.advance(NOTICE_MS);
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V106);
    // An activation leaves the rollovers its notice spanned to the next command.
    settle(h);
    let tiers = h.engine.params().expect("set").volume_tiers.clone();
    assert!(tiers.iter().all(|tier| tier.margin_discount_bps == 0));

    let mut above = h.engine.baseline_params().expect("set");
    above.volume_tiers[1..].iter_mut().for_each(|tier| tier.margin_discount_bps = 1_000);
    let mut first = h.engine.baseline_params().expect("set");
    first.volume_tiers[0].margin_discount_bps = 100;
    let (above, first) = (AdminCommand::SetParams(above), AdminCommand::SetParams(first));
    scheduled(h, PROPOSAL + 1, &above);
    scheduled(h, PROPOSAL + 2, &first);
    h.advance(NOTICE_MS);
    settle(h);
    refused(h, PROPOSAL + 1, above, "above its launch value 0");
    refused(h, PROPOSAL + 2, first, "zero at tier 0");
    freeze(h);
}

/// Applies `proposal`'s `command`, which must be refused for `reason`.
fn refused(h: &mut Harness, proposal: u64, command: AdminCommand, reason: &str) {
    let events = h.cmd(Command::ApplyProposal(Box::new(VotedChange { proposal, command })));
    assert!(matches!(events.last(), Some(Event::AdminRejected { reason: r }) if r.contains(reason)), "{events:?}");
}

/// Ticks until no senior-notes catch-up is left deferred (`V100`), so the next command applies in full.
fn settle(h: &mut Harness) {
    while h.cmd(Command::Tick).iter().any(|event| matches!(event, Event::CatchUpDeferred { .. })) {}
}

/// `price` moved `bps` either way, as a decimal.
fn away(price: Fixed, bps: i64) -> String {
    (price + price.mul_bps(bps)).to_string()
}

/// A trail of `bps` as an order names it.
fn trail(bps: i64) -> PositionLevels {
    PositionLevels {
        take_profit: None,
        stop_loss: None,
        trail: Some(Trail::named(bps)),
        guaranteed: false,
        premium_tenth_bps: None,
        sequence: None,
    }
}
