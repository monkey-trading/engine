//! The session's `V96` part: trailing stops on a position. A vote activates the version. A buy names a
//! trail of 150 bps, signed under `OrderWithTrail`, and its long takes it; a request narrowing the trail to
//! 100 bps starts it again from the index, and one past the widest trail is refused. A price a percent
//! higher lifts the stop, a pullback leaves it, and a price whose closing price reaches the stop fills
//! the whole long and removes the trail with the record prices it followed.

use engine_core::Fixed;
use engine_core::command::{AdminCommand, Command, OrderKind};
use engine_core::event::{Event, Reject};
use engine_core::levels::{LevelKind, LevelsRemoved, MAX_TRAIL_BPS, PositionLevels, Trail};
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;

use crate::common::close_spread::{attest, fund};
use crate::common::events::only_fill;
use crate::common::levels::{order_with, refused, removed, set, set_event, triggered};
use crate::common::{BTC, Client, Harness};
use crate::v81::{applied, mark, scheduled};
use crate::v93::freeze;

/// The seed of the key this part trades through.
const CLIENT_SEED: u8 = 0x96;
/// This part's proposal id.
const PROPOSAL: u64 = 310;

/// Activates `V96` by vote; then the trailing stops described above.
pub(crate) fn session(h: &mut Harness) {
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V96 };
    scheduled(h, PROPOSAL, &activation);
    h.advance(NOTICE_MS);
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V96);
    // An activation leaves the rollovers its notice spanned to the next command.
    h.cmd(Command::Tick);
    let start = mark(h, BTC);
    calm(h, start);

    let client = Client { expires_at: h.ts + 60_000, ..Client::new(CLIENT_SEED) };
    attest(h, &client);
    fund(h, &client, "1000000");

    // A buy naming a trail of 150 bps; a request narrowing it to 100 starts it from the index, and one past
    // the widest is refused.
    let quoted = OrderKind::Market { quoted: start, max_slippage_bps: None };
    let events = order_with(h, &client, BTC, Side::Buy, "0.1", quoted, false, trail(150));
    assert_eq!(set_event(&events), trail(150));
    let stop = |h: &Harness| h.engine.trailing_stop(client.account, BTC).expect("the long trails");
    assert!(stop(h) < away(start, -140), "{} {start}", stop(h));
    assert_eq!(set_event(&set(h, &client, BTC, trail(100))), trail(100));
    let first = stop(h);
    let events = set(h, &client, BTC, trail(MAX_TRAIL_BPS + 1));
    assert!(matches!(refused(&events), Reject::TrailOutOfRange { .. }), "{events:?}");

    // A price a percent higher lifts the stop and a pullback leaves it.
    let high = away(start, 100);
    assert!(triggered(&calm(h, high)).is_none());
    let lifted = stop(h);
    assert!(lifted > first, "{lifted} {first}");
    assert!(triggered(&calm(h, away(start, 50))).is_none());
    assert_eq!(stop(h), lifted);

    // A price whose closing price reaches the stop fills the whole long, and the trail goes.
    let events = calm(h, lifted);
    assert_eq!(triggered(&events).map(|(kind, _)| kind), Some(LevelKind::StopLoss));
    assert!(only_fill(&events).price <= lifted, "{events:?}");
    assert_eq!(removed(&events), LevelsRemoved::StopLoss);
    assert!(h.engine.markets()[&BTC].trail_peaks.is_empty());
    // The session ends holding a trail on a long and a resting order naming one, which the root binds.
    let now = mark(h, BTC);
    let quoted = OrderKind::Market { quoted: now, max_slippage_bps: None };
    order_with(h, &client, BTC, Side::Buy, "0.1", quoted, false, trail(150));
    let limit = OrderKind::Limit { price: away(now, -300) };
    let events = order_with(h, &client, BTC, Side::Buy, "0.1", limit, false, trail(150));
    assert!(events.iter().any(|event| matches!(event, Event::OrderAccepted { .. })), "{events:?}");
    assert_eq!(h.engine.markets()[&BTC].trail_peaks.held(), 1);
    // The trades realised results in the open emission period, which the session's end closes as `V93`'s does.
    freeze(h);
}

/// BTC priced at `mid` once the fast-move window has passed, so the move raises no stress.
fn calm(h: &mut Harness, mid: Fixed) -> Vec<Event> {
    h.advance(60_001);
    h.price(BTC, &mid.to_string())
}

/// A trail of `bps` as an order or a request names it.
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

/// `price` moved `bps` either way.
fn away(price: Fixed, bps: i64) -> Fixed {
    price + price.mul_bps(bps)
}
