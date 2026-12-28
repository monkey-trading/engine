//! Shared harness for the `V95` senior notes tests: staking in one-day epochs under `V95` with votes governing,
//! terms a vote sets, signed and screened subscriptions and redemptions, donations, and epoch closes.

use engine_core::access::{AccessDeposit, AccessPolicy};
use engine_core::auth::RequestAuth;
use engine_core::command::{AdminCommand, Command, NotesRequest};
use engine_core::eip712::{self, B256, notes_redemption_hash, notes_subscription_hash};
use engine_core::emissions::TokenUnits;
use engine_core::event::Event;
use engine_core::governance::{GovernanceConfig, PassedProposal, VotedChange, command_hash};
use engine_core::notes::NoteTerms;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::turns::{RegistryRotationSet, SetMember};
use engine_core::types::{AccountId, Millis};

use crate::common::close_spread::{attest, ceilings, evidence, fund, install_expect, source_key};
use crate::common::{Client, Harness, f};

pub const DAY_MS: Millis = 24 * 60 * 60 * 1000;
/// The vote contract the fixture records.
pub const VOTE: AccountId = AccountId([0x70; 20]);
/// The stakers, at 3:1.
pub const STAKER_A: AccountId = AccountId([0xa1; 20]);
pub const STAKER_B: AccountId = AccountId([0xa2; 20]);
/// The donor of house capital.
pub const DONOR: AccountId = AccountId([0xd0; 20]);

/// Terms with a 5% coupon, a 20% boost at every tier, coverage `coverage_bps`, a 28-day redemption notice and a
/// 35-day cut notice.
pub fn terms(coverage_bps: i64) -> NoteTerms {
    NoteTerms {
        coupon_bps: 500,
        tier_boosts_bps: vec![2_000],
        coverage_bps,
        redemption_notice_ms: 28 * DAY_MS,
        cut_notice_ms: 35 * DAY_MS,
    }
}

/// Staking in one-day epochs whose liquidity floor is `floor` USD, with the house's 100,000,000 USD of genesis
/// capital, under `version` with access screening, the vote contract recorded, two stakers at 3:1, a one-member
/// rotation set in effect and rotation on, so votes govern.
pub fn governed(version: ProtocolVersion, floor: &str) -> Harness {
    let mut h = voting(version, floor);
    let member = SetMember {
        candidate: AccountId([0xc1; 20]),
        admin_key: Client::operator().account,
        admin_pq_key_id: None,
        weight: TokenUnits(1),
    };
    let adoption = RegistryRotationSet {
        set: 1,
        epoch: 1,
        effective_at: h.ts,
        quorum: true,
        members: vec![member],
        block: h.log.len() as u64,
        chain_ref: "0xset:1".into(),
        input: None,
    };
    let events = h.cmd(Command::AdoptRotationSet(adoption));
    assert!(events.iter().any(|e| matches!(e, Event::RotationSetAdopted { .. })), "{events:?}");
    switch_rotation(&mut h, true);
    h
}

/// `governed` without the rotation set or rotation: the operator keeps its bounded commands.
pub fn voting(version: ProtocolVersion, floor: &str) -> Harness {
    let mut h = Harness::staking(f(floor), DAY_MS, 3 * DAY_MS);
    install_expect(&mut h, ceilings());
    h.admin(AdminCommand::SetAccessPolicy(AccessPolicy { source: source_key(), max_age_ms: 10 * DAY_MS }));
    h.admin(AdminCommand::ActivateProtocol { version });
    h.admin(AdminCommand::SetGovernance(GovernanceConfig { vote: VOTE, restriction_ttl_ms: DAY_MS }));
    for (account, amount) in [(STAKER_A, 3), (STAKER_B, 1)] {
        let (block, chain_ref) = (h.log.len() as u64, format!("0xstake:{}", h.log.len()));
        let events = h.cmd(Command::Stake { account, amount: TokenUnits(amount), block, chain_ref, input: None });
        assert!(matches!(events[..], [Event::Staked { .. }]), "{events:?}");
    }
    h
}

pub fn switch_rotation(h: &mut Harness, enabled: bool) {
    let (block, chain_ref) = (h.log.len() as u64, format!("0xrotation:{}", h.log.len()));
    let events = h.cmd(Command::SwitchRotation { enabled, election_cancelled: false, block, chain_ref, input: None });
    assert!(events.iter().any(|e| matches!(e, Event::RotationSwitched { .. })), "{events:?}");
}

/// Mirrors proposal `proposal` passing on `fast` with `command`.
pub fn pass(h: &mut Harness, proposal: u64, fast: bool, command: &AdminCommand) -> Vec<Event> {
    let (block, chain_ref) = (h.log.len() as u64, format!("0xvote:{proposal}:{}", h.log.len()));
    let command_hash = command_hash(command);
    let passed = PassedProposal {
        proposal,
        fast,
        command_hash,
        command: Some(command.clone()),
        block,
        chain_ref,
        set: None,
        yes_weight: None,
        total_weight: None,
        command_bytes: None,
        input: None,
    };
    h.cmd(Command::PassProposal(Box::new(passed)))
}

/// Sequences the node's `ApplyProposal` for `proposal` with `command`.
pub fn apply(h: &mut Harness, proposal: u64, command: &AdminCommand) -> Vec<Event> {
    h.cmd(Command::ApplyProposal(Box::new(VotedChange { proposal, command: command.clone() })))
}

/// Passes `command` as proposal `proposal`, waits out its notice and applies it, which must apply.
pub fn vote_in(h: &mut Harness, proposal: u64, command: &AdminCommand) -> Vec<Event> {
    let events = pass(h, proposal, false, command);
    assert!(matches!(events.last(), Some(Event::ProposalScheduled { .. })), "{events:?}");
    h.advance(NOTICE_MS);
    // From `V100` the node's ticks first accrue the epochs the notice spanned, a bounded few to a command.
    while h.engine.catch_up_pending(h.ts) {
        h.cmd(Command::Tick);
    }
    let events = apply(h, proposal, command);
    assert_eq!(events.last(), Some(&Event::AdminApplied), "{events:?}");
    events
}

/// Votes `terms` in as proposal `proposal`.
pub fn set_terms(h: &mut Harness, proposal: u64, terms: NoteTerms) -> Vec<Event> {
    vote_in(h, proposal, &AdminCommand::SetNoteTerms(terms))
}

/// A client from `seed`, declared and holding `amount`.
pub fn holder(h: &mut Harness, seed: u8, amount: &str) -> Client {
    let client = Client::new(seed);
    attest(h, &client);
    fund(h, &client, amount);
    client
}

/// `client`'s signed, screened subscription of `amount`.
pub fn subscribe(h: &mut Harness, client: &Client, amount: &str) -> Vec<Event> {
    let request = signed(h, client, amount, false, notes_subscription_hash);
    let hash = request_hash(client, &request, notes_subscription_hash);
    let ev = evidence(h, hash, Some(client.account), None);
    h.cmd(Command::AccessSubscribeNotes { request, evidence: ev })
}

/// `client`'s signed, screened redemption of `amount` of its claim.
pub fn redeem(h: &mut Harness, client: &Client, amount: &str) -> Vec<Event> {
    redeem_as(h, client, amount, false)
}

/// `client`'s signed, screened redemption of its whole claim, naming `amount`.
pub fn redeem_whole(h: &mut Harness, client: &Client, amount: &str) -> Vec<Event> {
    redeem_as(h, client, amount, true)
}

fn redeem_as(h: &mut Harness, client: &Client, amount: &str, whole: bool) -> Vec<Event> {
    let request = signed(h, client, amount, whole, notes_redemption_hash);
    let hash = request_hash(client, &request, notes_redemption_hash);
    let ev = evidence(h, hash, Some(client.account), None);
    h.cmd(Command::AccessRedeemNotes { request, evidence: ev })
}

/// A screened deposit of `amount` USD to the house from `DONOR`, credited as house capital with no claim.
pub fn donate(h: &mut Harness, amount: &str) {
    let deposit = AccessDeposit {
        account: None,
        payer: Some(DONOR),
        amount: f(amount),
        chain_ref: format!("0xdonate:{}", h.log.len()),
    };
    let ev = evidence(h, eip712::deposit_screening_hash(&deposit), None, Some(DONOR));
    let events = h.cmd(Command::AccessDeposit { deposit, evidence: ev });
    assert!(matches!(events[..], [Event::HouseCapitalMoved { .. }]), "{events:?}");
    h.house_capital += f(amount);
}

/// Moves to the end of the epoch now falls in, has the staking mirror pass it, and ticks, closing every epoch due
/// in turn.
pub fn close_due(h: &mut Harness) -> Vec<Event> {
    let config = h.engine.staking().expect("staking is initialised").config;
    let end = config.epoch_end(config.epochs_elapsed(h.ts));
    h.advance_to(end);
    let progress = Command::StakingProgress {
        block: h.log.len() as u64,
        block_hash: B256::repeat_byte(9),
        block_time: Some(end),
        named_turn: None,
    };
    let mut events = h.cmd(progress);
    assert!(!events.iter().any(|event| matches!(event, Event::AdminRejected { .. })), "{events:?}");
    events.extend(h.cmd(Command::Tick));
    events
}

/// The reason of the last event, a `NotesRejected`.
pub fn rejection(events: &[Event]) -> String {
    match events.last() {
        Some(Event::NotesRejected { reason, .. }) => format!("{reason:?}"),
        other => panic!("not a notes rejection: {other:?} in {events:?}"),
    }
}

type Hash = fn(&eip712::Eip712Domain, &NotesRequest, u64, Millis) -> B256;

fn signed(h: &Harness, client: &Client, amount: &str, whole: bool, hash: Hash) -> NotesRequest {
    let mut request = NotesRequest { account: client.account, amount: f(amount), whole, auth: None };
    let (nonce, expires_at) = (h.engine.next_request_nonce(client.account), h.ts + 60_000);
    let signature = eip712::sign(&client.key, &hash(&client.domain, &request, nonce, expires_at));
    request.auth = Some(RequestAuth { nonce, expires_at, signature, pq: None });
    request
}

fn request_hash(client: &Client, request: &NotesRequest, hash: Hash) -> B256 {
    let auth = request.auth.as_ref().expect("signed");
    hash(&client.domain, request, auth.nonce, auth.expires_at)
}
