//! The session's `V112` part: the pre-open window. A vote activates the version and another names the launch
//! windows. AAPL enters its window five minutes before its next open, a market order placed in it waits, and the
//! open's first price reopens AAPL and fills it at that price; the position then takes a stop loss, whose levels leaf
//! holds its place in sequence. The node then resumes from a log cut back to its last
//! checkpoint: the rollback is recorded and every market enters its window, in which a BTC price that reaches a
//! resting limit and the session's trailing stops fills nothing, a market order waits and the limit is cancelled, and
//! the window's end reopens BTC at one price. The session holds binaries again, as the `V111` part's does, and resumes from a second rollback before
//! it ends frozen, so the latest version's states hold a rollback and markets in their windows.

use engine_core::command::{AdminCommand, Command, OrderKind};
use engine_core::eip712::B256;
use engine_core::event::Event;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::params::ProtocolParams;
use engine_core::pre_open::{PreOpen, PreOpenWindows, Rollback};
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{MarketId, Millis, Side};

use crate::common::close_spread::{rest, trade};
use crate::common::events::{fills, only_fill};
use crate::common::levels::{levels, set};
use crate::common::{AAPL, BTC, Client, Harness};
use crate::v81::{applied, mark, scheduled};
use crate::v109::settle;

/// This part's proposal ids: the activation and the windows.
const PROPOSAL: u64 = 1_120;
/// The launch windows: 30 minutes after a rollback, 5 minutes ending at each open.
pub(crate) const WINDOWS: PreOpenWindows = PreOpenWindows { rollback_ms: 30 * 60 * 1000, session_ms: 5 * 60 * 1000 };

/// Activates `V112` and names the windows by vote, then reopens AAPL at its open and BTC after a rollback.
pub(crate) fn session(h: &mut Harness) {
    settle(h);
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V112 };
    let windows = AdminCommand::SetParams(ProtocolParams {
        pre_open: Some(WINDOWS),
        ..h.engine.baseline_params().expect("the parameters are set")
    });
    scheduled(h, PROPOSAL, &activation);
    scheduled(h, PROPOSAL + 1, &windows);
    h.advance(NOTICE_MS);
    settle(h);
    applied(h, PROPOSAL, activation);
    applied(h, PROPOSAL + 1, windows);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V112);
    // An activation leaves the rollovers its notice spanned to the next commands.
    settle(h);

    session_open(h);
    rollback(h);

    // The session ends holding contracts of the next binary ladders, as the `V111` part's does, and in the window
    // of a second rollback, so the latest version's states hold every record the root binds
    // (`tests/root_coverage.rs`).
    let start = mark(h, BTC);
    h.price(BTC, &start.to_string());
    crate::v109::hold_next_daily(h, &client(h), start);
    resume(h);
    crate::v93::freeze(h);
}

/// AAPL enters its window before its next open, a market order in it waits, and the open's first price fills it.
fn session_open(h: &mut Harness) {
    let price = mark(h, AAPL);
    let open = next_open(h, AAPL);
    h.advance_to(open - 4 * 60_000);
    settle(h);
    assert_eq!(h.engine.markets()[&AAPL].pre_open.map(|window| window.until), Some(open));
    let client = client(h);
    let events = trade(h, &client, AAPL, Side::Buy, "1", &price.to_string());
    let waiting = accepted(&events);
    assert!(fills(&events).is_empty(), "{events:?}");
    h.advance_to(open);
    let events = h.price(AAPL, &price.to_string());
    assert!(events.contains(&Event::MarketReopened { market: AAPL, index: price }), "{events:?}");
    let fill = only_fill(&events);
    assert_eq!((fill.account, fill.order_id, fill.index), (client.account, waiting, price), "{events:?}");
    // The position takes a stop loss under `V112`, so the levels leaf holds its place in sequence to the end.
    let stop = price.mul_bps(5_000).to_string();
    let events = set(h, &client, AAPL, levels(None, Some(&stop)));
    assert!(events.iter().any(|e| matches!(e, Event::PositionLevelsSet { .. })), "{events:?}");
    assert!(h.engine.accounts()[&client.account].levels[&AAPL].sequence.is_some());
}

/// The node resumes from its last checkpoint: nothing fills or is marked in the window, a market order waits and a
/// resting limit is cancelled, and the window's end reopens BTC at one price.
fn rollback(h: &mut Harness) {
    let start = mark(h, BTC);
    h.price(BTC, &start.to_string());
    let below = start.mul_bps(9_000);
    let limit = accepted(&rest(h, &client(h), BTC, Side::Buy, "0.01", OrderKind::Limit { price: below }));
    let until = resume(h);
    h.advance(60_000);
    let events = h.price(BTC, &start.mul_bps(8_500).to_string());
    assert!(fills(&events).is_empty() && mark(h, BTC) == start, "{events:?}");
    let client = client(h);
    let waiting = accepted(&trade(h, &client, BTC, Side::Buy, "0.01", &start.to_string()));
    let events = h.cmd(client.cancel(h.engine.next_request_nonce(client.account), limit));
    assert!(events.iter().any(|e| matches!(e, Event::OrderCancelled { order_id, .. } if *order_id == limit)));
    // BTC reopens where it stood, so the session's trailing stops, which the window's price passed, hold.
    h.advance_to(until);
    let reopening = start;
    let events = h.price(BTC, &reopening.to_string());
    assert!(events.contains(&Event::MarketReopened { market: BTC, index: reopening }), "{events:?}");
    let fill = only_fill(&events);
    assert_eq!((fill.order_id, fill.index), (waiting, reopening), "{events:?}");
}

/// Sequences the node's resumption from a log cut back to the last command, its checkpoint, a minute after it, and
/// returns when the window it starts ends.
pub(crate) fn resume(h: &mut Harness) -> Millis {
    let (checkpoint_seq, from_ms) = (h.log.len() as u64 - 1, h.ts);
    let checkpoint_root = B256::from(h.engine.state_root());
    h.advance(60_000);
    let resumed = Rollback { checkpoint_seq, checkpoint_root, from_ms, to_ms: from_ms + 30_000 };
    let events = h.cmd(Command::ResumeAfterRollback(resumed.clone()));
    assert!(events.contains(&Event::RolledBack(resumed)), "{events:?}");
    let until = h.ts + WINDOWS.rollback_ms;
    assert_eq!(h.engine.markets()[&BTC].pre_open, Some(PreOpen { from: h.ts, until }));
    until
}

/// The first open of `market`'s session more than ten minutes from now: the first minute it is open after one it
/// is shut.
pub(crate) fn next_open(h: &Harness, market: MarketId) -> Millis {
    let schedule = &h.engine.markets()[&market].spec.schedule;
    let minute = 60_000;
    let first = (h.ts / minute + 10) * minute;
    (first..)
        .step_by(minute as usize)
        .find(|at| !schedule.is_open(at - minute) && schedule.is_open(*at))
        .expect("an open")
}

/// The `V109` part's client, its requests expiring a minute on.
pub(crate) fn client(h: &Harness) -> Client {
    Client { expires_at: h.ts + 60_000, ..Client::new(crate::v109::CLIENT_SEED) }
}

/// The one order id `events` accepted.
pub(crate) fn accepted(events: &[Event]) -> u64 {
    let ids: Vec<_> = events
        .iter()
        .filter_map(|event| if let Event::OrderAccepted { order_id, .. } = event { Some(*order_id) } else { None })
        .collect();
    let [id] = ids[..] else { panic!("one order accepted: {events:?}") };
    id
}
