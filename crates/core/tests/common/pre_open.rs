//! Shared harness for the `V112` pre-open window tests: the weekend harness's log at the latest version, its
//! parameters naming the launch windows, 30 minutes after a rollback and 5 minutes ending at each open, with oil
//! and gold on Globex hours and no weekend margin, and readers of a reopening's events.

use engine_core::command::{Command, OrderKind};
use engine_core::eip712::B256;
use engine_core::event::Event;
use engine_core::params::ProtocolParams;
use engine_core::pre_open::{PreOpenWindows, Rollback};
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{MarketId, Millis, OrderId};

use crate::common::toxicity::v54_params;
use crate::common::weekend::{chicago, client, genesis_with, globex};
use crate::common::{Client, Harness, f};

/// The window after a rollback: 30 minutes.
pub const ROLLBACK_MS: Millis = 30 * 60 * 1000;
/// The window ending at each open: 5 minutes.
pub const SESSION_MS: Millis = 5 * 60 * 1000;

/// The launch windows.
pub fn windows() -> PreOpenWindows {
    PreOpenWindows { rollback_ms: ROLLBACK_MS, session_ms: SESSION_MS }
}

/// A fresh log at the latest version naming the launch windows, at the weekend harness's start, Tuesday 20 October
/// 2026, 09:00 in Chicago, with clients 1 and 2 each declared and holding 100,000 USD.
pub fn genesis() -> (Harness, Client, Client) {
    genesis_naming(Some(windows()))
}

/// `genesis`, its parameters naming `windows`.
pub fn genesis_naming(windows: Option<PreOpenWindows>) -> (Harness, Client, Client) {
    genesis_naming_at(ProtocolVersion::LATEST, windows)
}

/// `genesis_naming` at `version`.
pub fn genesis_naming_at(version: ProtocolVersion, windows: Option<PreOpenWindows>) -> (Harness, Client, Client) {
    let mut h = genesis_with(version, globex(vec![]), 0, 0, ProtocolParams { pre_open: windows, ..v54_params() });
    let (a, b) = (client(&mut h, 1, "100000"), client(&mut h, 2, "100000"));
    (h, a, b)
}

/// `genesis` with `params` as its parameters, naming the launch windows.
pub fn genesis_from(params: ProtocolParams) -> (Harness, Client, Client) {
    genesis_from_version(ProtocolVersion::LATEST, params)
}

/// `genesis_from` at `version`.
pub fn genesis_from_version(version: ProtocolVersion, params: ProtocolParams) -> (Harness, Client, Client) {
    let params = ProtocolParams { pre_open: Some(windows()), ..params };
    let mut h = genesis_with(version, globex(vec![]), 0, 0, params);
    let (a, b) = (client(&mut h, 1, "100000"), client(&mut h, 2, "100000"));
    (h, a, b)
}

/// Tuesday 20 October 2026 at `h:mi` in Chicago: oil shuts at 16:00 and opens again at 17:00.
pub fn tuesday(h: u32, mi: u32) -> Millis {
    chicago(2026, 10, 20, h, mi)
}

/// The rollback the node records when it resumes from a log cut back to checkpoint `checkpoint_seq`, stamped
/// `from_ms`, that dropped the commands to `to_ms`.
pub fn rollback(checkpoint_seq: u64, from_ms: Millis, to_ms: Millis) -> Rollback {
    Rollback { checkpoint_seq, checkpoint_root: B256::repeat_byte(0x12), from_ms, to_ms }
}

/// Sequences the node's resumption after `rollback`.
pub fn resume(h: &mut Harness, rollback: Rollback) -> Vec<Event> {
    h.cmd(Command::ResumeAfterRollback(rollback))
}

/// A market order's kind, quoted at `quoted`.
pub fn market_kind(quoted: &str) -> OrderKind {
    OrderKind::Market { quoted: f(quoted), max_slippage_bps: None }
}

/// The order ids `events` accepted, in order.
pub fn accepted(events: &[Event]) -> Vec<OrderId> {
    events
        .iter()
        .filter_map(|event| if let Event::OrderAccepted { order_id, .. } = event { Some(*order_id) } else { None })
        .collect()
}

/// The window's end `events` set for `market`, if they set one.
pub fn pre_open_until(events: &[Event], market: MarketId) -> Option<Millis> {
    events.iter().rev().find_map(|event| match event {
        Event::MarketPreOpen { market: at, until } if *at == market => Some(*until),
        _ => None,
    })
}

/// The reopening price `events` took for `market`, if they reopened it.
pub fn reopened_at(events: &[Event], market: MarketId) -> Option<engine_core::Fixed> {
    events.iter().find_map(|event| match event {
        Event::MarketReopened { market: at, index } if *at == market => Some(*index),
        _ => None,
    })
}

/// `client`'s signed cancel of `order_id`, expiring a minute on.
pub fn cancel(h: &mut Harness, client: &Client, order_id: OrderId) -> Vec<Event> {
    let (key, domain) = (client.key.clone(), client.domain.clone());
    let signer = Client { key, account: client.account, domain, expires_at: h.ts + 60_000 };
    let cmd = signer.cancel(h.engine.next_request_nonce(client.account), order_id);
    h.cmd(cmd)
}
