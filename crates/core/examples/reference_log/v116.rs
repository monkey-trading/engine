//! The session's `V116` part: a micro-step's complete witness. A vote activates the version, whose activation writes the
//! count leaf of each account with resting orders, pending markouts or bet holdings, one account a unit, moves each
//! market's trailing-stop peaks into a leaf of their own, and commits the listed markets and the size of each counted
//! set. A client then rests a BTC limit, trades so that a markout is queued and falls due, and a BTC price moves the
//! session's trailing stops. The session ends as the `V112` part's does, holding contracts of the next binary ladders
//! and in the window of a rollback.

use engine_core::command::{AdminCommand, OrderKind};
use engine_core::event::Event;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::toxicity::HORIZON_MS;
use engine_core::types::Side;

use crate::common::close_spread::{rest, trade};
use crate::common::{BTC, Client, Harness};
use crate::v81::{applied, mark, scheduled};
use crate::v109::settle;
use crate::v112::{WINDOWS, resume};

/// This part's proposal id.
const PROPOSAL: u64 = 1_160;

/// Activates `V116` by vote over a book with orders, markouts and bets, then trades under it.
pub(crate) fn session(h: &mut Harness) {
    // The `V115` part ends in the window of a rollback, which runs out and reopens BTC.
    h.advance(WINDOWS.rollback_ms);
    let start = mark(h, BTC);
    h.price(BTC, &start.to_string());
    settle(h);
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V116 };
    scheduled(h, PROPOSAL, &activation);
    h.advance(NOTICE_MS);
    settle(h);
    let counted = h.engine.accounts().keys().filter(|account| !h.engine.account_counts(**account).is_zero()).count();
    assert!(counted > 0, "the activation finds accounts with orders, markouts or bets to count");
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V116);
    // An activation leaves the rollovers its notice spanned to the next commands.
    settle(h);

    let client = client(h);
    let btc = mark(h, BTC);
    h.price(BTC, &btc.to_string());
    let events = rest(h, &client, BTC, Side::Buy, "0.001", OrderKind::Limit { price: btc.mul_bps(9_000) });
    assert!(events.iter().any(|event| matches!(event, Event::OrderAccepted { .. })), "{events:?}");
    let events = trade(h, &client, BTC, Side::Buy, "0.001", &btc.to_string());
    assert!(events.iter().any(|event| matches!(event, Event::Fill(_))), "{events:?}");
    h.advance(HORIZON_MS + 1_000);
    h.price(BTC, &btc.mul_bps(10_100).to_string());

    // The session ends holding contracts of the next binary ladders and in a rollback's window, as the `V112` part's
    // does, so the latest version's states hold every record the root binds (`tests/root_coverage.rs`).
    let start = mark(h, BTC);
    h.price(BTC, &start.to_string());
    crate::v109::hold_next_daily(h, &client, start);
    resume(h);
    crate::v93::freeze(h);
}

/// The session's binary client, which signs a minute ahead of now.
fn client(h: &Harness) -> Client {
    Client { expires_at: h.ts + 60_000, ..Client::new(crate::v109::CLIENT_SEED) }
}
