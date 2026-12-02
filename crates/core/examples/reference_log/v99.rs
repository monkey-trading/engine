//! The session's `V99` part: one-cancels-other orders. A vote activates the version. A pair across two
//! markets is refused; a breakout pair, a buy stop above the index and a sell stop below it, rests on one
//! nonce with each leg linked to the other, and a price through the buy stop fills it and cancels the sell
//! stop. A pair of reduce-only exits rests beside the long, a cancel of its stop cancels both, and a second
//! pair's limit fills the exit and cancels its stop. The session ends holding a resting pair, whose links the
//! root binds.

use engine_core::Fixed;
use engine_core::command::{AdminCommand, Command};
use engine_core::event::{CancelReason, Event, Reject};
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;

use crate::common::close_spread::{attest, fund};
use crate::common::events::{only_fill, rejection};
use crate::common::oco::{accepted, cancelled, limit, oco, reducing, stop};
use crate::common::{BTC, Client, ETH, Harness};
use crate::v81::{applied, mark, scheduled};
use crate::v93::freeze;

/// The seed of the key this part trades through.
const CLIENT_SEED: u8 = 0x99;
/// This part's proposal id.
const PROPOSAL: u64 = 311;

/// Activates `V99` by vote; then the pairs described above.
pub(crate) fn session(h: &mut Harness) {
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V99 };
    scheduled(h, PROPOSAL, &activation);
    h.advance(NOTICE_MS);
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V99);
    // An activation leaves the rollovers its notice spanned to the next command.
    h.cmd(Command::Tick);
    let start = mark(h, BTC);
    calm(h, start);

    let client = signer(h);
    attest(h, &client);
    fund(h, &client, "1000000");

    // A pair across two markets is refused whole.
    let across = [stop(1, BTC, Side::Buy, "0.1", &away(start, 100)), stop(2, ETH, Side::Sell, "1", &away(start, -100))];
    let events = oco(h, &client, across);
    assert!(matches!(rejection(&events), Reject::InvalidOrder { .. }), "{events:?}");

    // A breakout pair rests on one nonce; the buy stop fills at a price a percent and a half higher, and the
    // sell stop goes with it.
    let breakout =
        [stop(3, BTC, Side::Buy, "0.1", &away(start, 100)), stop(4, BTC, Side::Sell, "0.1", &away(start, -100))];
    let ids = accepted(&oco(h, &client, breakout));
    assert_eq!(ids.len(), 2);
    let events = calm(h, away(start, 150));
    assert_eq!(only_fill(&events).order_id, ids[0], "{events:?}");
    assert_eq!(cancelled(&events), [(ids[1], CancelReason::Linked)], "{events:?}");
    assert!(h.engine.accounts()[&client.account].orders.is_empty());

    // Two exits rest beside the long: a cancel of the stop cancels both.
    let exits = |take: &str, protect: &str| {
        [reducing(limit(5, BTC, Side::Sell, "0.05", take)), reducing(stop(6, BTC, Side::Sell, "0.05", protect))]
    };
    let ids = accepted(&oco(h, &client, exits(&away(start, 300), &away(start, 50))));
    let nonce = h.engine.next_request_nonce(client.account);
    let cancel = signer(h).cancel(nonce, ids[1]);
    let events = h.cmd(cancel);
    assert_eq!(cancelled(&events), [(ids[1], CancelReason::Client), (ids[0], CancelReason::Linked)], "{events:?}");

    // A second pair's take profit, 300 bps up, fills once the price is 340 up, past the close's spread, and cancels
    // its stop loss.
    let ids = accepted(&oco(h, &client, exits(&away(start, 300), &away(start, 50))));
    let events = calm(h, away(start, 340));
    assert_eq!(only_fill(&events).order_id, ids[0], "{events:?}");
    assert_eq!(cancelled(&events), [(ids[1], CancelReason::Linked)], "{events:?}");

    // The session ends holding a pair, which the root binds.
    let now = mark(h, BTC);
    let resting = [stop(7, BTC, Side::Buy, "0.1", &away(now, 100)), limit(8, BTC, Side::Buy, "0.1", &away(now, -300))];
    assert_eq!(accepted(&oco(h, &client, resting)).len(), 2);
    // The trades realised results in the open emission period, which the session's end closes as `V93`'s does.
    freeze(h);
}

/// The client, signing requests that expire a minute from now.
fn signer(h: &Harness) -> Client {
    Client { expires_at: h.ts + 60_000, ..Client::new(CLIENT_SEED) }
}

/// BTC priced at `mid` once the fast-move window has passed, so the move raises no stress.
fn calm(h: &mut Harness, mid: impl ToString) -> Vec<Event> {
    h.advance(60_001);
    h.price(BTC, &mid.to_string())
}

/// `price` moved `bps` either way, as a decimal.
fn away(price: Fixed, bps: i64) -> String {
    (price + price.mul_bps(bps)).to_string()
}
