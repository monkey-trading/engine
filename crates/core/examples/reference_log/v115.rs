//! The session's `V115` part: a reopening's triggered orders leave the levels they attach to its closes. A vote
//! activates the version; AAPL enters its window before its next open, a buy limit naming a stop loss rests in it and
//! a market buy waits behind it, and the open's first price reopens AAPL through both, so the limit fills, the market
//! buy fills, and the stop loss closes the position after the last order. The session ends in the window of a
//! rollback, as the `V112` part's does. A vote then lengthens the stress move window and prices fill it past 12
//! buckets, which merge. The lookahead's opens and the activation's refresh time are held by the unit and scenario
//! tests, as no log from an earlier version leaves either to differ.

use engine_core::command::{AdminCommand, OrderKind};
use engine_core::event::Event;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;

use crate::common::close_spread::trade;
use crate::common::events::fills;
use crate::common::levels::{levels, order_with};
use crate::common::{AAPL, BTC, Harness};
use crate::v81::{applied, mark, scheduled};
use crate::v109::settle;
use crate::v112::{WINDOWS, accepted, client, next_open, resume};

/// This part's proposal id.
const PROPOSAL: u64 = 1_150;

/// Activates `V115` by vote, then reopens AAPL through a triggered limit naming a stop loss.
pub(crate) fn session(h: &mut Harness) {
    // The `V114` part ends in the window of a rollback, which runs out and reopens BTC.
    h.advance(WINDOWS.rollback_ms);
    let start = mark(h, BTC);
    h.price(BTC, &start.to_string());
    settle(h);
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V115 };
    scheduled(h, PROPOSAL, &activation);
    h.advance(NOTICE_MS);
    settle(h);
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V115);
    // An activation leaves the rollovers its notice spanned to the next commands.
    settle(h);

    triggered_limit(h);
    lengthened_window(h);

    // The session ends in the window of a rollback, so the latest version's states hold every record the root binds
    // (`tests/root_coverage.rs`).
    let start = mark(h, BTC);
    h.price(BTC, &start.to_string());
    crate::v109::hold_next_daily(h, &client(h), start);
    resume(h);
    crate::v93::freeze(h);
}

/// In AAPL's window a buy limit names a stop loss and a market buy waits; the open's price, below both, fills the
/// limit, then the market buy, and the stop loss closes the position last.
fn triggered_limit(h: &mut Harness) {
    let price = mark(h, AAPL);
    let open = next_open(h, AAPL);
    h.advance_to(open - 4 * 60_000);
    settle(h);
    let client = client(h);
    let kind = OrderKind::Limit { price: price.mul_bps(9_800) };
    let named = levels(None, Some(&price.mul_bps(9_700).to_string()));
    let limit = accepted(&order_with(h, &client, AAPL, Side::Buy, "1", kind, false, named));
    let waiting = accepted(&trade(h, &client, AAPL, Side::Buy, "1", &price.to_string()));
    h.advance_to(open);
    let events = h.price(AAPL, &price.mul_bps(9_600).to_string());
    assert!(events.iter().any(|e| matches!(e, Event::MarketReopened { .. })), "{events:?}");
    let orders: Vec<_> = fills(&events).iter().map(|fill| fill.order_id).collect();
    assert_eq!(orders.len(), 3, "{events:?}");
    assert_eq!(&orders[..2], [limit, waiting], "{events:?}");
    assert!(!h.engine.accounts()[&client.account].positions.contains_key(&AAPL));
}

/// A vote lengthens the stress move window tenfold. Ten narrow buckets sit beside the wide ones the prices after it
/// fill, and the window holds at most 12 buckets, its oldest two merging past them.
fn lengthened_window(h: &mut Harness) {
    let mut params = h.engine.params().expect("the session sets parameters").clone();
    let narrow = params.stress_move_window_ms;
    params.stress_move_window_ms = 10 * narrow;
    let change = AdminCommand::SetParams(params);
    scheduled(h, PROPOSAL + 1, &change);
    h.advance(NOTICE_MS - narrow);
    let low = mark(h, BTC);
    for _ in 0..10 {
        h.advance(narrow / 10);
        h.price(BTC, &low.to_string());
    }
    settle(h);
    applied(h, PROPOSAL + 1, change);
    for _ in 0..8 {
        h.advance(narrow);
        h.price(BTC, &low.mul_bps(10_010).to_string());
    }
    let window = &h.engine.markets()[&BTC].stress.move_window;
    assert!(window.len() <= 12, "{} buckets", window.len());
}
