//! The session's `V107` part: binary options. A vote activates the version and names the binary parameters. The
//! operator, in office, sets BTC's volatility level, which has the engine list a daily and a weekly ladder. A trader
//! buys yes contracts, opens no ones and sells some back, each at the live quote; a sell through zero, a part
//! contract and a limit order are refused. The index then holds through the window before a daily's expiry, which
//! settles: the strikes below the average pay their yes side and those above their no side, each strike logging the
//! root over its holders' payouts, whose rows are derived, and the markets leave the state. The level is set again, the next ladders list, and the session ends holding yes and no contracts of them.

use engine_core::Fixed;
use engine_core::binary::{ExpiryKind, VolChange};
use engine_core::command::{AdminCommand, Command, OrderKind};
use engine_core::event::Event;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::params::ProtocolParams;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{MarketId, Side};

use crate::common::binaries::params;
use crate::common::close_spread::{attest, fund, trade};
use crate::common::{BTC, Client, Harness};
use crate::v76::office_seed;
use crate::v81::{applied, scheduled};

/// This part's first proposal id.
const PROPOSAL: u64 = 720;
/// The seed of the key this part trades through.
const CLIENT_SEED: u8 = 0xa5;
/// A level of 45 vol points, in bps of one.
const LEVEL: i64 = 4500;
const MINUTE_MS: i64 = 60_000;
/// A quote prices for a second in the session's markets, so the window is priced a second at a time.
const SECOND_MS: i64 = 1_000;

/// The binary markets of `kind` with `expiry_ms`, ascending by strike, with their strikes.
pub(crate) fn ladder(h: &Harness, kind: ExpiryKind, expiry_ms: i64) -> Vec<(Fixed, MarketId)> {
    let mut found: Vec<(Fixed, MarketId)> = h
        .engine
        .markets()
        .values()
        .filter_map(|m| {
            m.spec.binary.as_ref().filter(|b| b.kind == kind && b.expiry_ms == expiry_ms).map(|b| (b.strike, m.spec.id))
        })
        .collect();
    found.sort();
    found
}

/// The first daily expiry listed.
pub(crate) fn first_daily(h: &Harness) -> i64 {
    h.engine
        .markets()
        .values()
        .filter_map(|m| m.spec.binary.as_ref().filter(|b| b.kind == ExpiryKind::Daily).map(|b| b.expiry_ms))
        .min()
        .expect("a daily is listed")
}

pub(crate) fn set_level(h: &mut Harness) {
    let events =
        h.operate_as(office_seed(h), AdminCommand::SetBinaryVol(VolChange { underlying: BTC, level_bps: LEVEL }));
    assert_eq!(events.first(), Some(&Event::AdminApplied), "{events:?}");
}

pub(crate) fn quoted(h: &Harness, market: MarketId, side: Side) -> String {
    let quote = h.engine.binary_quote(market).expect("the market quotes");
    (if side == Side::Buy { quote.ask } else { quote.bid }).to_string()
}

fn refused(events: &[Event]) {
    assert!(events.iter().any(|event| matches!(event, Event::OrderRejected { .. })), "{events:?}");
    assert!(!events.iter().any(|event| matches!(event, Event::BinaryFilled(_))), "{events:?}");
}

/// Activates `V107` and names the parameters by vote, sets the level, trades, settles a daily, lists the next.
pub(crate) fn session(h: &mut Harness) {
    settle(h);
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V107 };
    let binaries = AdminCommand::SetParams(ProtocolParams {
        binaries: Some(params()).into(),
        ..h.engine.baseline_params().expect("the parameters are set")
    });
    scheduled(h, PROPOSAL, &activation);
    scheduled(h, PROPOSAL + 1, &binaries);
    h.advance(NOTICE_MS);
    settle(h);
    applied(h, PROPOSAL, activation);
    applied(h, PROPOSAL + 1, binaries);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V107);
    // An activation leaves the rollovers its notice spanned to the next command.
    h.cmd(Command::Tick);
    let start = h.engine.markets()[&BTC].mark.expect("BTC has traded");
    h.price(BTC, &start.to_string());
    assert!(h.engine.markets().values().all(|m| m.spec.binary.is_none()), "nothing lists with no level");

    set_level(h);
    let expiry = first_daily(h);
    let strikes = ladder(h, ExpiryKind::Daily, expiry);
    assert!(strikes.len() > 5, "{} strikes", strikes.len());
    let below = strikes.iter().rev().find(|(strike, _)| *strike < start).expect("a strike below the index").1;
    let above = strikes.iter().find(|(strike, _)| *strike > start).expect("a strike above the index").1;

    let client = Client { expires_at: h.ts + 60_000, ..Client::new(CLIENT_SEED) };
    attest(h, &client);
    fund(h, &client, "100000");
    let buy =
        |h: &mut Harness, market, qty: &str| trade(h, &client, market, Side::Buy, qty, &quoted(h, market, Side::Buy));
    let sell =
        |h: &mut Harness, market, qty: &str| trade(h, &client, market, Side::Sell, qty, &quoted(h, market, Side::Sell));
    // Yes below the index, no above it, part of the yes sold back; each at the quote.
    assert!(buy(h, below, "100").iter().any(|e| matches!(e, Event::BinaryFilled(_))));
    assert!(sell(h, above, "50").iter().any(|e| matches!(e, Event::BinaryFilled(_))));
    assert!(sell(h, below, "30").iter().any(|e| matches!(e, Event::BinaryFilled(_))));
    // Refused: through zero, a part contract and a resting order.
    refused(&sell(h, below, "71"));
    refused(&buy(h, below, "1.5"));
    let ask = h.engine.binary_quote(below).expect("quoted").ask;
    let limit = OrderKind::Limit { price: ask };
    refused(&crate::common::levels::order_with(
        h,
        &client,
        below,
        Side::Buy,
        "1",
        limit,
        false,
        engine_core::levels::PositionLevels::default(),
    ));
    assert_eq!(h.engine.accounts()[&client.account].binaries.len(), 2);

    // The index holds through the settlement window and the daily settles.
    h.advance_to(expiry - 31 * MINUTE_MS);
    h.price(BTC, &start.to_string());
    // Each holder's payout is a derived row under its strike's `binary_settled`, which no command logs.
    let (mut events, mut rows) = (Vec::new(), Vec::new());
    while h.ts < expiry {
        h.advance_to((h.ts + SECOND_MS).min(expiry));
        events.extend(h.price(BTC, &start.to_string()));
        rows.extend(h.engine.take_derived().binary_payouts);
    }
    events.extend(h.cmd(Command::Tick));
    rows.extend(h.engine.take_derived().binary_payouts);
    let paid: Vec<_> =
        rows.iter().filter(|row| row.account == client.account).map(|row| (row.market, row.payout)).collect();
    assert_eq!(paid, [(below, Fixed::from_int(70)), (above, Fixed::from_int(50))], "{events:?}");
    let settled = |market| {
        events.iter().find_map(|e| match e {
            Event::BinarySettled(s) if s.market == market => Some((s.holders, s.paid)),
            _ => None,
        })
    };
    assert_eq!(settled(below), Some((1, Fixed::from_int(70))), "{events:?}");
    assert_eq!(settled(above), Some((1, Fixed::from_int(50))), "{events:?}");
    assert!(!h.engine.markets().contains_key(&below) && h.engine.accounts()[&client.account].binaries.is_empty());

    // The next ladders list once the level is set again, and the session ends holding yes and no contracts of them.
    set_level(h);
    h.price(BTC, &start.to_string());
    let next = first_daily(h);
    assert!(next > expiry);
    let strikes = ladder(h, ExpiryKind::Daily, next);
    let yes = strikes.iter().rev().find(|(strike, _)| *strike < start).expect("a strike below the index").1;
    let no = strikes.iter().find(|(strike, _)| *strike > start).expect("a strike above the index").1;
    assert!(buy(h, yes, "25").iter().any(|e| matches!(e, Event::BinaryFilled(_))));
    assert!(sell(h, no, "10").iter().any(|e| matches!(e, Event::BinaryFilled(_))));
    crate::v93::freeze(h);
}

/// Ticks until no senior-notes catch-up is left deferred (`V100`), so the next command applies in full.
fn settle(h: &mut Harness) {
    while h.cmd(Command::Tick).iter().any(|event| matches!(event, Event::CatchUpDeferred { .. })) {}
}
