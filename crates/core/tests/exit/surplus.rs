//! A booked surplus in the exit terms: the vault decodes it with no payer, screening holds it, and its principal
//! counts among the held receipts, which the vault's attribution matches by counting surpluses too.

use engine_core::access::{AccessReject, SanctionsStatus};
use engine_core::event::Event;
use engine_core::protocol::ProtocolVersion;

use crate::common::f;
use crate::custody::{credit, custody_at, receipt};

fn a_booked_surplus_is_held_and_counts_among_the_held_receipts(version: ProtocolVersion) {
    let (mut h, [client, ..], _) = custody_at(version);
    h.engine.state_root();
    let before = h.engine.exit_proof(client).unwrap().terms.terms;
    let surplus = receipt(4, None, "10");
    let events = credit(&mut h, &surplus, None, SanctionsStatus::Clear);
    assert!(
        events.iter().any(|e| matches!(e, Event::DepositHeld { reason: AccessReject::PayerMissing, .. })),
        "{events:?}"
    );
    h.engine.state_root();
    let after = h.engine.exit_proof(client).unwrap().terms.terms;
    assert_eq!(after.deposit_cursor, before.deposit_cursor + 1);
    assert_eq!(after.held, before.held + f("10"));
    assert_eq!(after.held_receipts, before.held_receipts + f("10"));
}

#[test]
fn a_booked_surplus_is_held_and_counts_among_the_held_receipts_from_v77() {
    a_booked_surplus_is_held_and_counts_among_the_held_receipts(ProtocolVersion::V77);
}

#[test]
fn a_booked_surplus_is_held_and_counts_among_the_held_receipts_at_the_latest_version() {
    a_booked_surplus_is_held_and_counts_among_the_held_receipts(ProtocolVersion::LATEST);
}
