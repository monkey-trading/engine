//! The session's `V118` part: corporate snapshots per holder. A client takes AAPL short beside the `V109` part's
//! client, which holds it long, and three proposals pass together: a dividend on AAPL, the activation, and a second
//! dividend on AAPL at the session after the first's. Seven days on both dividends apply, the first's capture at
//! AAPL's close takes its holders into its snapshot under `V117`, and the activation applies after it, before the
//! open, splitting that snapshot into its holders' leaves one holder a unit; the open pays from those leaves. The
//! second dividend's capture writes each holder's leaf, and the part ends with it pending, holding a trail, an order
//! naming one and a pair of resting orders as the `V104` part's end does, and as the `V117` part's does: holding
//! contracts of the next binary ladders and in the window of a rollback, so the latest version's states hold every
//! record the root binds (`tests/root_coverage.rs`).

use engine_core::Fixed;
use engine_core::command::{AdminCommand, Command, OrderKind};
use engine_core::corporate::{Adjustment, CorporateAction};
use engine_core::event::Event;
use engine_core::levels::{PositionLevels, Trail};
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::session::Schedule;
use engine_core::types::{Millis, Side};

use crate::common::close_spread::{attest, fund, trade};
use crate::common::events::only_fill;
use crate::common::levels::order_with;
use crate::common::oco::{accepted, limit, oco, stop};
use crate::common::{AAPL, BTC, Client, Harness};
use crate::v81::{applied, mark, scheduled};
use crate::v109::settle;
use crate::v112::{client, next_open, resume};

/// This part's proposal ids: the first dividend, the activation and the second dividend.
const PROPOSAL: u64 = 1_180;
/// The seed of the key that takes AAPL short.
const SHORT_SEED: u8 = 0xe6;
/// The seed of the key that holds the records the root binds at the part's end.
const RECORDS_SEED: u8 = 0xe7;
const MINUTE_MS: Millis = 60_000;

/// Activates `V118` between a capture and its open, as described above.
pub(crate) fn session(h: &mut Harness) {
    settle(h);
    // A client shorts AAPL at its next open, beside the `V109` part's client's long.
    let price = mark(h, AAPL);
    h.advance_to(next_open(h, AAPL) + MINUTE_MS);
    settle(h);
    h.price(AAPL, &price.to_string());
    let short = Client { expires_at: h.ts + MINUTE_MS, ..Client::new(SHORT_SEED) };
    attest(h, &short);
    fund(h, &short, "100000");
    only_fill(&trade(h, &short, AAPL, Side::Sell, "3", &price.to_string()));

    // Both dividends leave AAPL's two trading days before their captures, from when they apply.
    let aapl = h.engine.markets()[&AAPL].spec.schedule.clone();
    let (close, open) = session_closes(&aapl, h.ts + NOTICE_MS, 2);
    let (later_close, later_open) = session_closes(&aapl, close, 1);
    let first = AdminCommand::ScheduleCorporateAction(dividend("v118-cash", close, open));
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V118 };
    let second = AdminCommand::ScheduleCorporateAction(dividend("v118-later", later_close, later_open));
    scheduled(h, PROPOSAL, &first);
    scheduled(h, PROPOSAL + 1, &activation);
    scheduled(h, PROPOSAL + 2, &second);
    h.advance(NOTICE_MS);
    settle(h);
    applied(h, PROPOSAL, first);
    applied(h, PROPOSAL + 2, second);

    // The capture under `V117` keeps the snapshot in the action's leaf; the activation splits it into its holders'.
    h.advance_to(close);
    let captured = caught_up(h);
    let holders = captured
        .iter()
        .find_map(|e| match e {
            Event::CorporateEntitlementsCaptured { id, accounts, .. } if id == "v118-cash" => Some(*accounts),
            _ => None,
        })
        .unwrap_or_else(|| panic!("the close captures the dividend's holders: {captured:?}"));
    assert!(holders >= 2, "the long and the short");
    assert_eq!(h.engine.corporate_actions()["v118-cash"].quantities.as_ref().map(|held| held.len()), Some(holders));
    h.advance(MINUTE_MS);
    applied(h, PROPOSAL + 1, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V118);
    let split = &h.engine.corporate_actions()["v118-cash"];
    assert_eq!((split.holders, &split.quantities), (Some(holders as u64), &None));
    // An activation leaves the rollovers its notice spanned to the next commands.
    settle(h);

    // The open pays each holder from its leaf, and the action takes its leaves with it.
    h.advance_to(open);
    let events = caught_up(h);
    let paid = events.iter().filter(|e| matches!(e, Event::CorporateDividend { id, .. } if id == "v118-cash"));
    assert_eq!(paid.count(), holders, "{events:?}");
    assert!(!h.engine.corporate_actions().contains_key("v118-cash"));
    // The second dividend's capture writes each holder's leaf, and it stays pending to the end.
    h.advance_to(later_close);
    caught_up(h);
    assert!(h.engine.corporate_actions()["v118-later"].holders.is_some_and(|held| held >= 2));

    let start = mark(h, BTC);
    h.price(BTC, &start.to_string());
    hold_records(h, start);
    crate::v109::hold_next_daily(h, &client(h), start);
    resume(h);
    crate::v93::freeze(h);
}

/// Leaves a trail on a BTC long, a resting order naming one and a pair of resting orders, whose record prices and
/// link the root binds (`tests/root_coverage.rs`), as the `V104` part's end does: the earlier parts' prices have moved
/// the session's trails off the book.
fn hold_records(h: &mut Harness, now: Fixed) {
    let client = Client { expires_at: h.ts + MINUTE_MS, ..Client::new(RECORDS_SEED) };
    attest(h, &client);
    fund(h, &client, "1000000");
    let trail = PositionLevels {
        take_profit: None,
        stop_loss: None,
        trail: Some(Trail::named(150)),
        guaranteed: false,
        premium_tenth_bps: None,
        sequence: None,
    };
    let quoted = OrderKind::Market { quoted: now, max_slippage_bps: None };
    let events = order_with(h, &client, BTC, Side::Buy, "0.1", quoted, false, trail);
    assert!(h.engine.trailing_stop(client.account, BTC).is_some(), "{events:?}");
    let below = OrderKind::Limit { price: now - now.mul_bps(300) };
    let events = order_with(h, &client, BTC, Side::Buy, "0.1", below, false, trail);
    assert!(events.iter().any(|event| matches!(event, Event::OrderAccepted { .. })), "{events:?}");
    let pair = [
        stop(7, BTC, Side::Buy, "0.1", &(now + now.mul_bps(100)).to_string()),
        limit(8, BTC, Side::Buy, "0.1", &(now - now.mul_bps(300)).to_string()),
    ];
    assert_eq!(accepted(&oco(h, &client, pair)).len(), 2);
}

/// Ticks until no catch-up is left deferred, as `settle` does, returning every tick's events.
fn caught_up(h: &mut Harness) -> Vec<Event> {
    let mut all = Vec::new();
    loop {
        let events = h.cmd(Command::Tick);
        let deferred = events.iter().any(|event| matches!(event, Event::CatchUpDeferred { .. }));
        all.extend(events);
        if !deferred {
            return all;
        }
    }
}

/// A dividend of a dollar a share on AAPL, nothing withheld, before `close` and ex at `open`.
fn dividend(id: &str, close: Millis, open: Millis) -> CorporateAction {
    let adjustment = Adjustment::Dividend { gross_per_unit: Fixed::ONE, withholding_rate: Fixed::ZERO };
    CorporateAction { id: id.into(), market: AAPL, previous_close: close, ex_open: open, adjustment }
}

/// The `count`th session close of `schedule` after `after`, and the open after it, found minute by minute.
fn session_closes(schedule: &Schedule, after: Millis, count: usize) -> (Millis, Millis) {
    let minutes = |from: Millis| (from / MINUTE_MS + 1..).map(|minute| minute * MINUTE_MS);
    let close = minutes(after)
        .filter(|at| schedule.is_open(at - 1) && !schedule.is_open(*at))
        .nth(count - 1)
        .expect("the schedule closes");
    let open = minutes(close).find(|at| schedule.is_open(*at)).expect("the schedule opens");
    (close, open)
}
