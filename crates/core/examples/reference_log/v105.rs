//! The session's `V105` part: a portfolio close-out scores a group's later member at the stress level its fill pays
//! once the earlier members are closed. A vote activates the version, and a client buys BTC-USD under it, naming a
//! trail, so the state it leaves holds a trailing stop's record prices and a resting order's trail, as the earlier parts' states do. The rule
//! needs a group naming a market and its knock-out market, which the session's grids do not, so the case that
//! reaches it is `tests/portfolio_closeouts/family.rs`.

use engine_core::command::{AdminCommand, Command, OrderKind};
use engine_core::event::Event;
use engine_core::levels::{PositionLevels, Trail};
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;

use crate::common::close_spread::{attest, fund};
use crate::common::levels::order_with;
use crate::common::{BTC, Client, Harness};
use crate::v81::{applied, mark, scheduled};

/// The seed of the key this part trades through.
const CLIENT_SEED: u8 = 0xb5;
/// This part's proposal id.
const PROPOSAL: u64 = 970;

/// Activates `V105` by vote; then a long that trails.
pub(crate) fn session(h: &mut Harness) {
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V105 };
    scheduled(h, PROPOSAL, &activation);
    h.advance(NOTICE_MS);
    // The week's boundaries are caught up a few at a time, ahead of the command that applies the vote.
    while h.cmd(Command::Tick).iter().any(|event| matches!(event, Event::CatchUpDeferred { .. })) {}
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V105);
    while h.cmd(Command::Tick).iter().any(|event| matches!(event, Event::CatchUpDeferred { .. })) {}

    let start = mark(h, BTC);
    h.advance(60_001);
    h.price(BTC, &start.to_string());
    let client = Client { expires_at: h.ts + 60_000, ..Client::new(CLIENT_SEED) };
    attest(h, &client);
    fund(h, &client, "100000");
    let quoted = OrderKind::Market { quoted: start, max_slippage_bps: None };
    let trail = PositionLevels {
        take_profit: None,
        stop_loss: None,
        trail: Some(Trail::named(150)),
        guaranteed: false,
        premium_tenth_bps: None,
        sequence: None,
    };
    let held = h.engine.markets()[&BTC].trail_peaks.held();
    let events = order_with(h, &client, BTC, Side::Buy, "0.1", quoted, false, trail);
    assert!(events.iter().any(|event| matches!(event, Event::Fill(_))), "{events:?}");
    assert_eq!(h.engine.markets()[&BTC].trail_peaks.held(), held + 1);
    // And a resting order naming one, whose trail the root binds.
    let limit = OrderKind::Limit { price: start - start.mul_bps(300) };
    let events = order_with(h, &client, BTC, Side::Buy, "0.1", limit, false, trail);
    assert!(events.iter().any(|event| matches!(event, Event::OrderAccepted { .. })), "{events:?}");
    crate::v93::freeze(h);
}
