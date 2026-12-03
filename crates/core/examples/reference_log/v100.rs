//! The session's `V100` part: the senior notes' hardening. A vote activates the version. A client subscribes, and a
//! gap of six staking epochs with no command passes, the mirror's frontier already at its end: the first command accrues
//! four epochs' coupon, closes nothing and is deferred, the next accrues the other two and closes every epoch due on
//! whole claims. The client then redeems its whole claim, paid after the redemption notice, so the session freezes again
//! as a carry's source must, with no notes held.

use alloy_primitives::B256;
use engine_core::command::{AdminCommand, Command};
use engine_core::event::Event;
use engine_core::notes::MAX_NOTE_EPOCHS_PER_COMMAND;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;

use crate::common::close_spread::{attest, fund};
use crate::common::notes::{redeem_whole, subscribe};
use crate::common::{Client, Harness};
use crate::v81::{applied, scheduled};
use crate::v93::freeze;

/// The seed of the key this part subscribes through.
const CLIENT_SEED: u8 = 0x9a;
/// This part's proposal id.
const PROPOSAL: u64 = 651;
/// Epochs the gap spans, more than one command accrues.
const GAP_EPOCHS: i64 = 6;

/// Activates `V100` by vote; then the gap described above.
pub(crate) fn session(h: &mut Harness) {
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V100 };
    scheduled(h, PROPOSAL, &activation);
    h.advance(NOTICE_MS);
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V100);
    // An activation leaves the rollovers its notice spanned to the next command.
    h.cmd(Command::Tick);

    let client = Client { expires_at: h.ts + 60_000, ..Client::new(CLIENT_SEED) };
    attest(h, &client);
    fund(h, &client, "600000");
    let events = subscribe(h, &client, "500000");
    assert!(matches!(events.last(), Some(Event::NotesSubscribed(_))), "{events:?}");

    // The node is down for six epochs, and the mirror's frontier reaches the gap's end.
    let config = h.engine.staking().expect("the session staked").config;
    let end = h.ts + GAP_EPOCHS * config.epoch_ms;
    let (block, block_hash) = (99_000_000 + h.log.len() as u64, B256::repeat_byte(0x99));
    let progress = Command::StakingProgress { block, block_hash, block_time: Some(end), named_turn: None };
    let events = h.cmd(progress);
    assert!(!events.iter().any(|event| matches!(event, Event::AdminRejected { .. })), "{events:?}");
    h.advance_to(end);
    let accruals = |events: &[Event]| events.iter().filter(|event| matches!(event, Event::NotesAccrued(_))).count();
    let closes =
        |events: &[Event]| events.iter().filter(|event| matches!(event, Event::DistributionEpochClosed { .. })).count();
    let before = h.engine.notes().unwrap().accrued_epochs;
    let mut deferred = 0;
    while h.engine.catch_up_pending(h.ts) {
        let events = h.cmd(Command::Tick);
        assert!(events.iter().any(|event| matches!(event, Event::CatchUpDeferred { .. })), "{events:?}");
        assert_eq!((accruals(&events), closes(&events)), (MAX_NOTE_EPOCHS_PER_COMMAND as usize, 0), "{events:?}");
        deferred += 1;
    }
    assert!(deferred > 0, "the gap passed more epochs than one command accrues");
    // The command that finds the rest accrues it and closes every epoch due, on claims accrued whole.
    let events = h.cmd(Command::Tick);
    assert!(!events.iter().any(|event| matches!(event, Event::CatchUpDeferred { .. })), "{events:?}");
    assert!(closes(&events) > 0, "{events:?}");
    assert_eq!(h.engine.notes().unwrap().accrued_epochs, before + GAP_EPOCHS as u64);

    // The client redeems its whole claim, paid after the notice: the node's ticks accrue its epochs in turn first.
    let claim = h.engine.notes().unwrap().holdings()[&client.account].claim;
    let events = redeem_whole(h, &client, &claim.to_string());
    let Some(Event::NotesRedemptionQueued(queued)) = events.last() else { panic!("queued: {events:?}") };
    h.advance_to(queued.due);
    while h.engine.catch_up_pending(h.ts) {
        h.cmd(Command::Tick);
    }
    let events = h.cmd(Command::Tick);
    assert!(
        events.iter().any(|event| matches!(event, Event::NotesRedeemed(paid) if paid.claim.is_zero())),
        "{events:?}"
    );
    assert!(h.engine.notes().unwrap().holdings().is_empty());
    freeze(h);
}
