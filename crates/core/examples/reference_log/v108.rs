//! The session's `V108` part: the operator's hybrid key. A vote activates the version, which the log takes only
//! once the operator's ML-DSA-65 key id is recorded, as the node records it beside the activation. The operator in
//! office then signs with both halves: a command with its ECDSA signature alone, or with another ML-DSA-65 key's
//! signature, is refused, and one with both applies. A client request carrying an ML-DSA-65 part is refused and
//! spends no nonce. Then the handovers that name an address alone: a turn naming another member is refused at its
//! boundary, and, rotation being off, an installation of another key, which ends the turns, is refused when it comes
//! due. (An election is refused at its mirror once the log holds rotation sets, so none comes due here.) The pair
//! then moves by a signed rotation that names the new address with its ML-DSA-65 key's id. The session then holds
//! binaries again, which the state root binds, and ends frozen, as `V93`'s does, for the carried log's source.

use engine_core::auth::{Operator, RequestAuth};
use engine_core::binary::ExpiryKind;
use engine_core::command::{AdminCommand, AdminRequest, Command};
use engine_core::eip712;
use engine_core::election::RegistryInstallation;
use engine_core::event::{Event, Reject};
use engine_core::hybrid::{PqAuth, PqPublicKey, PqSignature, pq_message};
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::turns::{DAY_MS, RegistryTurn, TurnReason, boundary};
use engine_core::types::{AccountId, Side};
use ml_dsa::{ExpandedSigningKey, MlDsa65, Seed};

use crate::common::close_spread::{attest, fund, trade};
use crate::common::{BTC, Client, Harness, harness_pq_public};
use crate::v76::office_seed;
use crate::v81::{applied, mark, scheduled};
use crate::v107::{first_daily, ladder, quoted, set_level};

/// This part's proposal id.
const PROPOSAL: u64 = 1_080;
/// The seed of the key this part's client request is signed with.
const CLIENT_SEED: u8 = 0xd8;
/// The seed of an ML-DSA-65 key the log does not record.
const STRANGER_PQ_SEED: u8 = 0xd9;
/// The seed of the key this part's trader holds binaries through.
const TRADER_SEED: u8 = 0xda;
/// The seed of the admin key the refused installation names.
const INSTALLED_SEED: u8 = 0xdb;
/// The seed of the address the pair rotates to.
const NEXT_SEED: u8 = 0xdc;

/// Activates the version by vote, then the operator's commands and a client's request.
pub(crate) fn session(h: &mut Harness) {
    settle(h);
    let activation = AdminCommand::ActivateProtocol { version: ProtocolVersion::V108 };
    scheduled(h, PROPOSAL, &activation);
    h.advance(NOTICE_MS);
    settle(h);
    // The harness records its ML-DSA-65 key's id before the activation, as the node does.
    applied(h, PROPOSAL, activation);
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V108);
    let pq_key_id = h.engine.operator().and_then(|operator| operator.pq_key_id);
    assert_eq!(pq_key_id, Some(harness_pq_public().key_id()));

    let seed = office_seed(h);
    let office = Client { expires_at: h.ts + 60_000, ..Client::new(seed) };
    let command = AdminCommand::SetNotice { text: "Signed with both halves of the operator's key.".into() };
    let nonce = h.engine.next_request_nonce(office.account);
    // ECDSA alone, and ECDSA with an ML-DSA-65 key the log does not record, are refused and spend no nonce.
    assert_eq!(refusal(&h.cmd(office.admin(nonce, command.clone()))), "invalid signature");
    let Command::SignedAdmin(request) = office.admin_hybrid(nonce, command.clone()) else { unreachable!() };
    let digest = eip712::admin_hash(&office.domain, &command, nonce, office.expires_at);
    let auth = RequestAuth { pq: Some(stranger_pq(digest)), ..request.auth.clone() };
    let stranger = Command::SignedAdmin(Box::new(AdminRequest { command: command.clone(), auth }));
    assert_eq!(refusal(&h.cmd(stranger)), "invalid signature");
    assert_eq!(h.engine.next_request_nonce(office.account), nonce);
    // Both halves apply.
    let events = h.cmd(Command::SignedAdmin(request));
    assert_eq!(events.first(), Some(&Event::AdminApplied), "{events:?}");
    assert_eq!(
        h.engine.notice().map(|notice| notice.text.as_str()),
        Some("Signed with both halves of the operator's key.")
    );

    // A client's cancel carrying an ML-DSA-65 part is refused before its nonce.
    let client = Client { expires_at: h.ts + 60_000, ..Client::new(CLIENT_SEED) };
    let Command::CancelOrder { account, order_id, auth } = client.cancel(0, 1) else { unreachable!() };
    let mut auth = auth.expect("signed");
    let digest = eip712::cancel_hash(&client.domain, account, order_id, 0, client.expires_at);
    auth.pq = Some(stranger_pq(digest));
    let events = h.cmd(Command::CancelOrder { account, order_id, auth: Some(auth) });
    assert_eq!(events, vec![Event::OrderRejected { account, client_id: 0, reason: Reject::InvalidSignature }]);
    assert_eq!(h.engine.next_request_nonce(account), 0);
    handovers(h);
    hold_binaries(h);
    crate::v93::freeze(h);
}

/// The handovers that name an address alone, each refused when it comes due with the pair kept, then a rotation of
/// the pair to a new address, which the new key signs under from its time.
fn handovers(h: &mut Harness) {
    let office = h.engine.operator().copied().expect("an operator");
    // A turn naming another member of the set in effect, drawn for a turn after any already drawn.
    let (set, member) = h
        .engine
        .daily_turns()
        .sets
        .iter()
        .rev()
        .find(|(_, set)| set.effective_at <= h.ts)
        .and_then(|(id, set)| set.members.iter().find(|member| member.admin_key != office.address).map(|m| (*id, *m)))
        .expect("a set in effect names another member");
    let drawn = h.engine.daily_turns().assigned.keys().last().copied().unwrap_or(0);
    let turn = (drawn + 1..).find(|turn| boundary(*turn).expect("in range") > h.ts + DAY_MS).expect("a later turn");
    let (candidate, admin_key) = (member.candidate, member.admin_key);
    let block = 108_000_001;
    let assignment = RegistryTurn {
        turn,
        set,
        position: 0,
        reason: TurnReason::Draw,
        candidate,
        admin_key,
        block,
        chain_ref: "0xturn:108:0".into(),
        release: None,
        generation: None,
        input: None,
    };
    let events = h.cmd(Command::AssignTurn(assignment));
    assert!(matches!(events.last(), Some(Event::TurnAssigned { .. })), "{events:?}");
    h.advance_to(boundary(turn).expect("in range"));
    let events = h.cmd(Command::Tick);
    assert!(events.iter().any(|event| matches!(event, Event::TurnRefused { turn: t, .. } if *t == turn)), "{events:?}");
    assert_eq!(h.engine.operator().copied(), Some(office));
    settle(h);

    // Rotation is off, with drawn turns standing: an installation of another key ends them, and is refused when it
    // comes due.
    assert!(!h.engine.operator_election().rotation_enabled);
    let installed = Client::new(INSTALLED_SEED).account;
    let installation = RegistryInstallation {
        candidate: AccountId([0xdd; 20]),
        admin_key: installed,
        admin_pq_key_id: None,
        block: 108_000_002,
        chain_ref: "0xinstall:108".into(),
        release: None,
        input: None,
    };
    assert!(matches!(h.cmd(Command::InstallOperator(installation)).last(), Some(Event::OperatorInstalled { .. })));
    h.advance(NOTICE_MS);
    let events = h.cmd(Command::Tick);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::InstallationRefused { admin_key, .. } if *admin_key == installed)),
        "{events:?}"
    );
    assert_eq!(h.engine.operator().copied(), Some(office));
    settle(h);

    // The operator in office rotates the pair to a new address with its ML-DSA-65 key, which signs from its time.
    let next = Client::new(NEXT_SEED).account;
    let rotation = AdminCommand::RotateOperator { address: next, pq_key_id: office.pq_key_id };
    assert_eq!(h.operate_as(office_seed(h), rotation).first(), Some(&Event::AdminApplied));
    h.advance(NOTICE_MS);
    settle(h);
    let notice = AdminCommand::SetNotice { text: "Signed by the rotated pair.".into() };
    assert_eq!(h.operate_as(NEXT_SEED, notice).first(), Some(&Event::AdminApplied));
    assert_eq!(h.engine.operator().copied(), Some(Operator { address: next, ..office }));
}

/// Has a trader hold yes and no contracts of a daily ladder listed again, as the session after `V107` does, so the
/// states the root binds hold binaries: the operator in office sets the level with both halves, which lists it.
fn hold_binaries(h: &mut Harness) {
    set_level(h);
    let start = mark(h, BTC);
    h.price(BTC, &start.to_string());
    let strikes = ladder(h, ExpiryKind::Daily, first_daily(h));
    let yes = strikes.iter().rev().find(|(strike, _)| *strike < start).expect("a strike below the index").1;
    let no = strikes.iter().find(|(strike, _)| *strike > start).expect("a strike above the index").1;
    let trader = Client { expires_at: h.ts + 60_000, ..Client::new(TRADER_SEED) };
    attest(h, &trader);
    fund(h, &trader, "100000");
    let bought = trade(h, &trader, yes, Side::Buy, "25", &quoted(h, yes, Side::Buy));
    assert!(bought.iter().any(|event| matches!(event, Event::BinaryFilled(_))), "{bought:?}");
    let sold = trade(h, &trader, no, Side::Sell, "10", &quoted(h, no, Side::Sell));
    assert!(sold.iter().any(|event| matches!(event, Event::BinaryFilled(_))), "{sold:?}");
}

/// The reason an admin command was refused.
fn refusal(events: &[Event]) -> String {
    events
        .iter()
        .find_map(|event| match event {
            Event::AdminRejected { reason } => Some(reason.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no refusal in {events:?}"))
}

/// The ML-DSA-65 signature over `digest` by a key the log does not record.
fn stranger_pq(digest: eip712::B256) -> PqAuth {
    let key = ExpandedSigningKey::<MlDsa65>::from_seed(&Seed::from([STRANGER_PQ_SEED; 32]));
    let signature = key.sign_deterministic(&pq_message(digest), &[]).expect("an empty context");
    PqAuth {
        public_key: PqPublicKey::from_bytes(&key.verifying_key().encode()).expect("1952 bytes"),
        signature: PqSignature::from_bytes(&signature.encode()).expect("3309 bytes"),
    }
}

/// Ticks until no senior-notes catch-up is left deferred (`V100`), so the next command applies in full.
fn settle(h: &mut Harness) {
    while h.cmd(Command::Tick).iter().any(|event| matches!(event, Event::CatchUpDeferred { .. })) {}
}
