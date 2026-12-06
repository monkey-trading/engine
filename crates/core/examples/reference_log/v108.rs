//! The session's `V108` part: the operator's hybrid key. A vote activates the version, which the log takes only
//! once the operator's ML-DSA-65 key id is recorded, as the node records it beside the activation. The operator in
//! office then signs with both halves: a command with its ECDSA signature alone, or with another ML-DSA-65 key's
//! signature, is refused, and one with both applies. A client request carrying an ML-DSA-65 part is refused and
//! spends no nonce. The session then holds binaries again, which the state root binds, and ends frozen, as `V93`'s does,
//! for the carried log's source.

use engine_core::auth::RequestAuth;
use engine_core::binary::ExpiryKind;
use engine_core::command::{AdminCommand, AdminRequest, Command};
use engine_core::eip712;
use engine_core::event::{Event, Reject};
use engine_core::hybrid::{PqAuth, PqPublicKey, PqSignature, pq_message};
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::Side;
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
    hold_binaries(h);
    crate::v93::freeze(h);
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
