//! The session's `V95` part: senior notes. A vote activates the version. The operator's own terms and a fast-path
//! vote are refused, and a vote opens the notes at k = 3, applying seven days later. A donation seeds the junior
//! equity, and a client subscribes. The epoch's end accrues the client's coupon, and the staking mirror then passes
//! it, so the close measures its excess after the coupon. A vote cutting the coupon waits out the cut
//! notice. The client redeems its whole claim, paid after the redemption notice at a note's value then, and the cut
//! applies once its notice has run. The session then freezes again as a carry's source must, with no notes held.

use alloy_primitives::B256;
use engine_core::access::AccessDeposit;
use engine_core::command::{AdminCommand, Command};
use engine_core::eip712;
use engine_core::event::Event;
use engine_core::governance::VotedChange;
use engine_core::notes::{NoteTerms, NoteTermsSet};
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{AccountId, Millis};

use crate::common::close_spread::{attest, evidence, fund};
use crate::common::notes::{redeem_whole, subscribe};
use crate::common::{Client, Harness, f};
use crate::v56::pass;
use crate::v76::office_seed;
use crate::v81::{applied, scheduled};
use crate::v93::freeze;

/// The seed of the key this part subscribes through.
const CLIENT_SEED: u8 = 0x95;
/// The first of this part's proposal ids.
const PROPOSAL: u64 = 643;
/// The donor of this part's house capital.
const DONOR: AccountId = AccountId([0x95; 20]);
const DAY_MS: Millis = 24 * 60 * 60 * 1000;

/// Activates `V95` by vote; then the notes described above.
pub(crate) fn session(h: &mut Harness) {
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V95 };
    scheduled(h, PROPOSAL, &activation);
    h.advance(NOTICE_MS);
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V95);
    // An activation leaves the rollovers its notice spanned to the next command.
    h.cmd(Command::Tick);

    let open = NoteTerms {
        coupon_bps: 500,
        tier_boosts_bps: vec![0, 1_000],
        coverage_bps: 30_000,
        redemption_notice_ms: 28 * DAY_MS,
        cut_notice_ms: 35 * DAY_MS,
    };
    let command = AdminCommand::SetNoteTerms(open.clone());
    let events = h.operate_as(office_seed(h), command.clone());
    assert!(matches!(events.last(), Some(Event::AdminRejected { .. })), "{events:?}");
    let events = pass(h, PROPOSAL + 1, true, Some(command.clone()));
    assert!(matches!(events.last(), Some(Event::ProposalRefused { .. })), "{events:?}");
    scheduled(h, PROPOSAL + 2, &command);
    h.advance(NOTICE_MS);
    applied(h, PROPOSAL + 2, command);
    assert_eq!(h.engine.notes().map(|notes| &notes.terms), Some(&open));
    // A vote cutting the coupon, mirrored now, ahead of the staking frontier the close below records.
    let cut = NoteTerms { coupon_bps: 400, ..open };
    let cutting = AdminCommand::SetNoteTerms(cut.clone());
    scheduled(h, PROPOSAL + 3, &cutting);

    // A donation seeds the junior equity, and a client subscribes.
    let deposit =
        AccessDeposit { account: None, payer: Some(DONOR), amount: f("1000000"), chain_ref: "0xdonation:95".into() };
    let ev = evidence(h, eip712::deposit_screening_hash(&deposit), None, Some(DONOR));
    let events = h.cmd(Command::AccessDeposit { deposit, evidence: ev });
    assert!(matches!(events[..], [Event::HouseCapitalMoved { .. }]), "{events:?}");
    let client = Client { expires_at: h.ts + 60_000, ..Client::new(CLIENT_SEED) };
    attest(h, &client);
    fund(h, &client, "600000");
    let events = subscribe(h, &client, "500000");
    assert!(matches!(events.last(), Some(Event::NotesSubscribed(_))), "{events:?}");

    // The first command at the end of the oldest epoch not yet closed accrues the coupon, before the close the mirror
    // lets in.
    let staking = h.engine.staking().expect("the session staked");
    let end = staking.config.epoch_end(staking.epoch).max(h.ts + DAY_MS);
    h.advance_to(end);
    let (block, block_hash) = (95_000_000 + h.log.len() as u64, B256::repeat_byte(0x95));
    let progress = Command::StakingProgress { block, block_hash, block_time: Some(end), named_turn: None };
    let mut events = h.cmd(progress);
    events.extend(h.cmd(Command::Tick));
    let accrued = events.iter().position(|event| matches!(event, Event::NotesAccrued(_))).expect("an accrual");
    let closed = events.iter().rposition(|event| matches!(event, Event::DistributionEpochClosed { .. }));
    assert!(closed.is_some_and(|closed| accrued < closed), "{events:?}");

    // The cut waits out the cut notice while the client holds notes.
    h.advance(NOTICE_MS);
    let voted = VotedChange { proposal: PROPOSAL + 3, command: cutting };
    let events = h.cmd(Command::ApplyProposal(Box::new(voted)));
    let waits = Event::NoteTermsSet(NoteTermsSet { terms: cut.clone(), applies_at: Some(h.ts + 35 * DAY_MS) });
    assert!(events.contains(&waits) && events.last() == Some(&Event::AdminApplied), "{events:?}");
    let applies_at = h.ts + 35 * DAY_MS;

    // The client redeems its whole claim, paid after the notice, before the cut applies.
    let claim = h.engine.notes().unwrap().holdings()[&client.account].claim;
    let events = redeem_whole(h, &client, &claim.to_string());
    let Some(Event::NotesRedemptionQueued(queued)) = events.last() else { panic!("queued: {events:?}") };
    let due = queued.due;
    while h.ts + DAY_MS < due {
        h.advance(DAY_MS);
        h.cmd(Command::Tick);
    }
    h.advance_to(due);
    let events = h.cmd(Command::Tick);
    assert!(
        events.iter().any(|event| matches!(event, Event::NotesRedeemed(paid) if paid.claim.is_zero())),
        "{events:?}"
    );
    assert!(h.engine.notes().unwrap().holdings().is_empty());
    while h.ts + DAY_MS < applies_at {
        h.advance(DAY_MS);
        h.cmd(Command::Tick);
    }
    h.advance_to(applies_at);
    let events = h.cmd(Command::Tick);
    assert!(events.contains(&Event::NoteTermsSet(NoteTermsSet { terms: cut.clone(), applies_at: None })), "{events:?}");
    assert_eq!(h.engine.notes().unwrap().terms, cut);
    freeze(h);
}
