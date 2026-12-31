//! This module writes the session's `V123` part, which moves the largest parts of the remaining state into leaves of
//! their own.
//!
//! One vote activates the version. The vote is mirrored at the vote contract's next event, as the `V121` part's
//! counters require. The activation then moves each part into its own leaf, one part a unit. The seven parts that the
//! state always holds move first, whether or not their holders are present:
//!
//! - the parameters' binary terms and offset grid;
//! - the pending notice and the offset grid of launch;
//! - the listing that a waiting ceiling adoption binds;
//! - the restrictions and their markets' baselines.
//!
//! BTC's binary windows and volatility level and each benchmark's dated rates move after them.
//!
//! The session then ends in the same way as the `V122` part. BTC's volatility level is set again. That writes its part
//! and lists the next ladders, and each command counts their windows. The client holds contracts of them, and a
//! rollback's window opens. The receipts the `V122` part credited above the frontier stay. The latest version's states
//! therefore hold every record the root binds (`tests/root_coverage.rs`).

use engine_core::command::AdminCommand;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;

use crate::common::{BTC, Harness};
use crate::v81::{applied, mark};
use crate::v109::settle;
use crate::v112::{WINDOWS, client, resume};
use crate::v122::scheduled;

/// The proposal id of this part's activation.
const PROPOSAL: u64 = 1_230;

/// Activates `V123` by vote and ends the session, as the module's documentation describes.
pub(crate) fn session(h: &mut Harness) {
    // The `V122` part ends in the window of a rollback, which runs out and reopens BTC.
    h.advance(WINDOWS.rollback_ms);
    settle(h);
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V123 };
    scheduled(h, PROPOSAL, &activation);
    h.advance(NOTICE_MS);
    settle(h);
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V123);

    let start = mark(h, BTC);
    crate::v109::hold_next_daily(h, &client(h), start);
    resume(h);
    crate::v93::freeze(h);
}
