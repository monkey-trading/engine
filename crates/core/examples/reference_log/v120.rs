//! The session's `V120` part: the dispute's horizon. A vote activates the version while the time its notice spans
//! leaves rollovers behind, and the commands after it catch up on them under the guard, each counted only where its
//! bound reaches a sixteenth of the horizon, which no command of a session does, so each gives the result it gave
//! before. The guard's deferral and refusal need traces past a horizon no session reaches, and `tests/trace_horizon.rs`
//! holds them under small ones. The session ends as the `V112` part's does, holding contracts of the next binary
//! ladders and in the window of a rollback, so the latest version's states hold every record the root binds
//! (`tests/root_coverage.rs`).

use engine_core::command::AdminCommand;
use engine_core::machine::Horizon;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;

use crate::common::{BTC, Harness};
use crate::v81::{applied, mark, scheduled};
use crate::v109::settle;
use crate::v112::{WINDOWS, client, resume};

/// This part's proposal id: the activation.
const PROPOSAL: u64 = 1_200;

/// Activates `V120` by vote and catches up under its guard.
pub(crate) fn session(h: &mut Harness) {
    // The `V119` part ends in the window of a rollback, which runs out and reopens BTC.
    h.advance(WINDOWS.rollback_ms);
    settle(h);
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V120 };
    scheduled(h, PROPOSAL, &activation);
    h.advance(NOTICE_MS);
    settle(h);
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V120);
    // An activation leaves the rollovers its notice spanned to the next commands, which catch up on them under the
    // guard, counting none.
    settle(h);
    assert_eq!(h.engine.trace_units(), None);
    assert_eq!(h.engine.horizon(), Horizon::RELEASE);

    let start = mark(h, BTC);
    h.price(BTC, &start.to_string());
    crate::v109::hold_next_daily(h, &client(h), start);
    resume(h);
    crate::v93::freeze(h);
}
