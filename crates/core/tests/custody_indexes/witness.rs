//! A micro-step's witness from `V119`: a withdrawal's reservation and approval, which move only the queue's tickets and
//! head, prove from their witnesses, and no witness that drops the custody indexes proves any unit.

use engine_core::event::Event;
use engine_core::protocol::ProtocolVersion;
use engine_core::witness::WitnessError;

use super::common::close_spread::{attest, fund};
use super::common::weekend::withdraw;
use super::common::witness::prove_log;
use super::common::{BTC, Client};
use super::support;

#[test]
fn a_witness_that_drops_the_custody_indexes_is_refused_from_v119() {
    let mut h = support::harness(ProtocolVersion::V119);
    let client = Client::new(0x6a);
    attest(&mut h, &client);
    fund(&mut h, &client, "500");
    h.price(BTC, "100000");
    for amount in ["100", "50"] {
        let events = withdraw(&mut h, &client, amount);
        assert!(events.iter().any(|event| matches!(event, Event::WithdrawalApproved { .. })), "{events:?}");
    }
    let (mut tried, mut queued, mut approved) = (0, 0, 0);
    let proved = prove_log(&h.log, |unit| {
        let Some(pruned) = unit.witness.without(&["custody_indexes"]) else { return };
        tried += 1;
        let events = &unit.outcome.report.events;
        queued += usize::from(events.iter().any(|event| matches!(event, Event::WithdrawalQueued { .. })));
        approved += usize::from(events.iter().any(|event| matches!(event, Event::WithdrawalApproved { .. })));
        // Without the indexes the step would run the queue under the rules before `V119` and reach another root.
        let refusal = pruned.step(unit.input).err();
        assert!(matches!(refusal, Some(WitnessError::Malformed(_))), "seq {}: {refusal:?}", unit.input.sequenced().seq);
    });
    assert!(proved.sparse > 0 && tried == proved.sparse, "{proved:?}: {tried} tried");
    assert!(
        queued >= 2 && approved >= 2,
        "the reservations and approvals prove from their witnesses: {queued}, {approved}"
    );
}
