//! The session's `V109` part: a binary expiry settled by ticks. A vote activates the version; the daily the `V108` part
//! holds contracts of settles under its rules in the commands the vote's notice spans. The operator sets BTC's
//! volatility level again, which lists
//! the next ladders, and a trader holds yes below the index and no above it. The index holds through the window before
//! the daily's expiry: the price at the expiry settles nothing and the strikes stay listed, and the tick at it pays
//! each strike's holder, each strike's `binary_settled` leaving none to pay. A strike with more holders than one
//! command pays, `MAX_BINARY_PAYOUTS_PER_COMMAND`, is exercised by `tests/binaries/split.rs` and the mass-event
//! benchmark. The session ends holding contracts of the next ladders, frozen as `V93`'s does.

use engine_core::Fixed;
use engine_core::binary::ExpiryKind;
use engine_core::command::{AdminCommand, Command};
use engine_core::event::Event;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{MarketId, Side};

use crate::common::close_spread::{attest, fund, trade};
use crate::common::{BTC, Client, Harness};
use crate::v81::{applied, mark, scheduled};
use crate::v107::{first_daily, ladder, set_level};

/// This part's proposal id.
const PROPOSAL: u64 = 1_090;
/// The seed of the key this part trades through.
pub(crate) const CLIENT_SEED: u8 = 0xdd;
const MINUTE_MS: i64 = 60_000;
/// A quote prices for a second in the session's markets, so the window is priced a second at a time.
const SECOND_MS: i64 = 1_000;

/// Activates `V109` by vote, then holds contracts through a daily's expiry, which the tick at it settles.
pub(crate) fn session(h: &mut Harness) {
    settle(h);
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V109 };
    scheduled(h, PROPOSAL, &activation);
    h.advance(NOTICE_MS);
    settle(h);
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V109);
    assert!(h.engine.accounts().values().all(|a| a.binaries.is_empty()), "the V108 part's contracts have settled");
    // An activation leaves the rollovers its notice spanned to the next command.
    h.cmd(Command::Tick);
    let start = mark(h, BTC);
    h.price(BTC, &start.to_string());

    set_level(h);
    let expiry = first_daily(h);
    let strikes = ladder(h, ExpiryKind::Daily, expiry);
    let below = strikes.iter().rev().find(|(strike, _)| *strike < start).expect("a strike below the index").1;
    let above = strikes.iter().find(|(strike, _)| *strike > start).expect("a strike above the index").1;
    let client = Client { expires_at: h.ts + 60_000, ..Client::new(CLIENT_SEED) };
    attest(h, &client);
    fund(h, &client, "100000");
    bet(h, &client, below, Side::Buy, "40");
    bet(h, &client, above, Side::Sell, "20");

    // The index holds through the window. The price at the expiry settles nothing; the tick at it settles both.
    h.advance_to(expiry - 31 * MINUTE_MS);
    h.price(BTC, &start.to_string());
    let mut events = Vec::new();
    while h.ts < expiry {
        h.advance_to((h.ts + SECOND_MS).min(expiry));
        events.extend(h.price(BTC, &start.to_string()));
    }
    assert!(!events.iter().any(|e| matches!(e, Event::BinarySettled(_))), "{events:?}");
    assert!(h.engine.markets().contains_key(&below) && h.engine.markets().contains_key(&above));
    let events = h.cmd(Command::Tick);
    let rows = h.engine.take_derived().binary_payouts;
    let paid: Vec<_> =
        rows.iter().filter(|row| row.account == client.account).map(|row| (row.market, row.payout)).collect();
    assert_eq!(paid, [(below, Fixed::from_int(40)), (above, Fixed::from_int(20))], "{events:?}");
    let settled = |market| {
        events.iter().find_map(|e| match e {
            Event::BinarySettled(s) if s.market == market => Some((s.holders, s.remaining)),
            _ => None,
        })
    };
    assert_eq!((settled(below), settled(above)), (Some((1, 0)), Some((1, 0))), "{events:?}");
    assert!(!h.engine.markets().contains_key(&below) && h.engine.accounts()[&client.account].binaries.is_empty());

    // The next ladders list once the level is set again, and the session ends holding yes and no contracts of them.
    let next = hold_next_daily(h, &client, start);
    assert!(next > expiry);
    crate::v93::freeze(h);
}

/// Sets BTC's volatility level again, which lists the next ladders, and has `client` hold yes contracts below the
/// index `start` and no contracts above it, of the first daily expiry, which it returns.
pub(crate) fn hold_next_daily(h: &mut Harness, client: &Client, start: Fixed) -> i64 {
    set_level(h);
    h.price(BTC, &start.to_string());
    let next = first_daily(h);
    let strikes = ladder(h, ExpiryKind::Daily, next);
    let yes = strikes.iter().rev().find(|(strike, _)| *strike < start).expect("a strike below the index").1;
    let no = strikes.iter().find(|(strike, _)| *strike > start).expect("a strike above the index").1;
    bet(h, client, yes, Side::Buy, "25");
    bet(h, client, no, Side::Sell, "10");
    next
}

/// `client`'s market order of `qty` contracts of `market` on `side` at the live quote, which fills.
fn bet(h: &mut Harness, client: &Client, market: MarketId, side: Side, qty: &str) {
    let quote = h.engine.binary_quote(market).expect("the market quotes");
    let quoted = if side == Side::Buy { quote.ask } else { quote.bid };
    let events = trade(h, client, market, side, qty, &quoted.to_string());
    assert!(events.iter().any(|e| matches!(e, Event::BinaryFilled(_))), "{events:?}");
}

/// Ticks until no senior-notes catch-up is left deferred (`V100`), so the next command applies in full.
pub(crate) fn settle(h: &mut Harness) {
    while h.cmd(Command::Tick).iter().any(|event| matches!(event, Event::CatchUpDeferred { .. })) {}
}
