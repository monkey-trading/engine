//! This module writes the session's `ProtocolVersion::NOTICE_LEAVES` part, which moves each market's pending listing
//! notice into a leaf of its own.
//!
//! One vote activates the version. The activation visits each market with a notice, launch bands or a proposed
//! listing, one market in each unit, and moves the market's notice when it has one. The session holds no notice by
//! then. While rotation is on, the engine rejects the operator's listing and markup notices, and the session's votes
//! relist markets without one. The activation therefore moves no notice here.
//!
//! The vault log holds a notice when it activates the version (`vault_notice`). It relists the notice's market once the
//! notice is due (`vault_relisting`). `tests/binaries/notices.rs` also tests the move.
//!
//! The session then ends in the same way as the part before.

use engine_core::command::AdminCommand;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;

use crate::common::{BTC, Harness};
use crate::v81::{applied, mark};
use crate::v109::settle;
use crate::v112::{WINDOWS, client, resume};
use crate::v122::scheduled;

/// The proposal id of this part's activation.
const PROPOSAL: u64 = 1_270;

/// Activates `ProtocolVersion::NOTICE_LEAVES` by vote and ends the session, as the module's documentation describes.
pub(crate) fn session(h: &mut Harness) {
    // The part before ends in the window of a rollback, which runs out and reopens BTC.
    h.advance(WINDOWS.rollback_ms);
    settle(h);
    assert!(h.engine.operator_bounds().markups.is_empty(), "no notice is pending while rotation is on");
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::NOTICE_LEAVES };
    scheduled(h, PROPOSAL, &activation);
    h.advance(NOTICE_MS);
    settle(h);
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::NOTICE_LEAVES);

    let start = mark(h, BTC);
    crate::v109::hold_next_daily(h, &client(h), start);
    resume(h);
    crate::v93::freeze(h);
}

/// Leaves a notice of BTC's markup pending on the vault log (`v125::vault`), due a notice period from now. The vault
/// log's activation then moves the notice into a leaf of its own.
pub(crate) fn vault_notice(h: &mut Harness) {
    let markup_bps = h.engine.markets()[&BTC].spec.financing.markup_bps + 1;
    h.operator_admin(AdminCommand::AnnounceMarkup { market: BTC, markup_bps, effective_at: h.ts + NOTICE_MS });
}

/// Relists BTC at the markup that `vault_notice` announced, once the notice is due. The relisting reads the notice from
/// its own leaf and spends it.
pub(crate) fn vault_relisting(h: &mut Harness) {
    let notice = h.engine.operator_bounds().markups.get(&BTC).map(|notice| (**notice).clone());
    let notice = notice.expect("the vault log's notice");
    h.advance_to(notice.effective_at);
    let mut spec = h.engine.markets()[&BTC].spec.clone();
    spec.financing.markup_bps = notice.markup_bps.expect("a markup notice names the markup");
    h.operator_admin(AdminCommand::UpsertMarket(spec));
    assert!(h.engine.operator_bounds().markups.is_empty(), "the relisting spends the notice");
}
