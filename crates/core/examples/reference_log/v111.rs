//! The session's `V111` part: the registry's admin key pairs. A vote activates the version. A rotation set naming one
//! ML-DSA-65 key id for two members is refused; one naming each member's pair is adopted, and a turn drawn from it,
//! which names its member's address alone, takes the id the set named beside it and hands the operator's role to the
//! pair at its boundary: the pair signs, and the pair before it is refused. Rotation being off, an installation naming
//! a pair then ends the turns and hands over to that pair when it comes due. The session then holds binaries again
//! and ends frozen, as the `V110` part's does.

use engine_core::auth::Operator;
use engine_core::command::{AdminCommand, Command};
use engine_core::election::RegistryInstallation;
use engine_core::emissions::TokenUnits;
use engine_core::event::Event;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::turns::{DAY_MS, RegistryRotationSet, RegistryTurn, SetMember, TurnReason, boundary};
use engine_core::types::AccountId;

use crate::common::{BTC, Client, Harness, OPERATOR_SEED, pq_public};
use crate::v81::{applied, scheduled};
use crate::v109::settle;

/// This part's proposal id.
const PROPOSAL: u64 = 1_110;
/// The seeds of the two members' admin keys, each the seed of both halves of its pair.
const MEMBER_SEEDS: [u8; 2] = [0xe1, 0xe2];
/// The seed of the installed admin key's address, whose ML-DSA-65 key is the harness's (`OPERATOR_SEED`), so the
/// parts after this one sign as the harness does.
const INSTALLED_SEED: u8 = 0xe3;

/// Activates `V111` by vote, then a turn and an installation that each hand over a pair.
pub(crate) fn session(h: &mut Harness) {
    settle(h);
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V111 };
    scheduled(h, PROPOSAL, &activation);
    h.advance(NOTICE_MS);
    settle(h);
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V111);
    // An activation leaves the rollovers its notice spanned to the next commands.
    settle(h);

    turn(h);
    installation(h);

    // The session ends holding contracts of the next binary ladders, as the `V110` part's does, so the latest
    // version's states hold every record the root binds (`tests/root_coverage.rs`).
    let start = crate::v81::mark(h, BTC);
    h.price(BTC, &start.to_string());
    let client = Client { expires_at: h.ts + 60_000, ..Client::new(crate::v109::CLIENT_SEED) };
    crate::v109::hold_next_daily(h, &client, start);
    crate::v93::freeze(h);
}

/// A set naming one ML-DSA-65 key twice is refused, a set naming each member's pair is adopted, and a turn drawn
/// from it hands the role to its member's pair at its boundary.
fn turn(h: &mut Harness) {
    let before = h.engine.operator().copied().expect("an operator");
    let set = h.engine.daily_turns().sets.keys().last().map_or(1, |last| last + 1);
    let member = |i: usize| SetMember {
        candidate: AccountId([0xe0 + i as u8; 20]),
        admin_key: Client::new(MEMBER_SEEDS[i]).account,
        admin_pq_key_id: Some(pq_public(MEMBER_SEEDS[i]).key_id()),
        weight: TokenUnits(50),
    };
    let shared = vec![member(0), SetMember { admin_pq_key_id: member(0).admin_pq_key_id, ..member(1) }];
    let events = h.cmd(adoption(h, set, shared, "0xset:111:shared"));
    assert!(matches!(&events[..], [Event::ElectionRejected { .. }]), "{events:?}");
    assert!(!h.engine.is_staking_credited("0xset:111:shared"));
    let events = h.cmd(adoption(h, set, vec![member(0), member(1)], "0xset:111:0"));
    assert!(matches!(events.last(), Some(Event::RotationSetAdopted { .. })), "{events:?}");

    let turn = (0..).find(|turn| boundary(*turn).expect("in range") > h.ts + 8 * DAY_MS).expect("a later turn");
    let begins = boundary(turn).expect("in range");
    h.advance_to(begins - DAY_MS);
    // The catch-ups the days passed owe run first, so the mirror applies in full.
    settle(h);
    let drawn = member(0);
    let assignment = RegistryTurn {
        turn,
        set,
        position: 0,
        reason: TurnReason::Draw,
        candidate: drawn.candidate,
        admin_key: drawn.admin_key,
        block: next_block(h),
        chain_ref: "0xturn:111:0".into(),
        release: None,
        generation: None,
        input: None,
    };
    let events = h.cmd(Command::AssignTurn(assignment));
    assert!(
        matches!(events.last(), Some(Event::TurnAssigned { admin_pq_key_id, applies_at, .. })
            if *admin_pq_key_id == drawn.admin_pq_key_id && *applies_at == begins),
        "{events:?}"
    );
    h.advance_to(begins);
    settle(h);
    let pair = Operator { address: drawn.admin_key, pq_key_id: drawn.admin_pq_key_id, ..before };
    assert_eq!(h.engine.operator().copied(), Some(pair));

    // The member's pair signs, and the pair before it signs nothing.
    let notice = AdminCommand::SetNotice { text: "Signed by the turn's pair.".into() };
    assert_eq!(operate_paired(h, MEMBER_SEEDS[0], MEMBER_SEEDS[0], notice.clone()).first(), Some(&Event::AdminApplied));
    let refused = h.operate_as(seed_of(before.address), notice);
    assert!(refused.iter().any(|event| matches!(event, Event::AdminRejected { .. })), "{refused:?}");
}

/// Rotation being off, an installation naming a pair ends the turns, and hands the role to the pair when it comes
/// due.
fn installation(h: &mut Harness) {
    assert!(!h.engine.operator_election().rotation_enabled);
    let before = h.engine.operator().copied().expect("an operator");
    let pq_key_id = Some(pq_public(OPERATOR_SEED).key_id());
    let installed = Client::new(INSTALLED_SEED).account;
    let installation = RegistryInstallation {
        candidate: AccountId([0xe3; 20]),
        admin_key: installed,
        admin_pq_key_id: pq_key_id,
        block: next_block(h),
        chain_ref: "0xinstall:111".into(),
        release: None,
        input: None,
    };
    let events = h.cmd(Command::InstallOperator(installation));
    assert!(
        matches!(events.last(), Some(Event::OperatorInstalled { admin_pq_key_id, .. }) if *admin_pq_key_id == pq_key_id),
        "{events:?}"
    );
    assert!(h.engine.daily_turns().in_effect.is_none(), "the installation ends the turns");
    h.advance(NOTICE_MS);
    settle(h);
    assert_eq!(h.engine.operator().copied(), Some(Operator { address: installed, pq_key_id, ..before }));
    let notice = AdminCommand::SetNotice { text: "Signed by the installed pair.".into() };
    assert_eq!(h.operate_as(INSTALLED_SEED, notice).first(), Some(&Event::AdminApplied));
}

/// The adoption of set `set` naming `members`, taking effect a day after the log's notice.
fn adoption(h: &Harness, set: u32, members: Vec<SetMember>, chain_ref: &str) -> Command {
    let effective_at = h.ts + NOTICE_MS + DAY_MS;
    let (block, chain_ref) = (next_block(h), chain_ref.to_owned());
    Command::AdoptRotationSet(RegistryRotationSet {
        set,
        epoch: 111,
        effective_at,
        quorum: true,
        members,
        block,
        chain_ref,
        input: None,
    })
}

/// A block past every one the staking mirror has read.
fn next_block(h: &Harness) -> u64 {
    let staking = h.engine.staking().expect("the session staked");
    let completed = staking.completed_through.map_or(0, |completed| completed.block);
    staking.mirrored_through.unwrap_or(0).max(completed) + 1
}

/// The seed of the session key whose address is `address`.
fn seed_of(address: AccountId) -> u8 {
    (1..=u8::MAX).find(|seed| Client::new(*seed).account == address).expect("a session key")
}

/// Applies `command` signed by the key from `seed` with both halves, its ML-DSA-65 key from `pq_seed`.
fn operate_paired(h: &mut Harness, seed: u8, pq_seed: u8, command: AdminCommand) -> Vec<Event> {
    let signer = Client { expires_at: h.ts + 60_000, ..Client::new(seed) };
    let nonce = h.engine.next_request_nonce(signer.account);
    h.cmd(signer.admin_paired(nonce, command, pq_seed))
}
