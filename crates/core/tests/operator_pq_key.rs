//! The operator's hybrid key from `V108`, through `Engine::apply`: the activation needs the operator's ML-DSA-65
//! key id recorded, every admin command then needs both halves under the operator's pair, a client request
//! carrying an ML-DSA-65 part is refused, and `RotateOperator` names the pair. Address-only handovers are in
//! `operator_pq_key/handovers.rs`, and the registry's pairs from `V111` in `operator_pq_key/registry_pairs.rs`.

mod common;
#[path = "operator_pq_key/handovers.rs"]
mod handovers;
#[path = "operator_pq_key/registry_pairs.rs"]
mod registry_pairs;

use common::{BTC, Client, Harness, f, harness_pq_auth, harness_pq_public, operator};
use engine_core::Engine;
use engine_core::access::{AccessPolicy, EligibilityClass, EligibilityRequest};
use engine_core::auth::RequestAuth;
use engine_core::command::{AdminCommand, AdminRequest, Command, Sequenced};
use engine_core::eip712::{self, B256};
use engine_core::event::{Event, Reject};
use engine_core::hybrid::{PqAuth, PqPublicKey, PqSignature, pq_message};
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use ml_dsa::{ExpandedSigningKey, MlDsa65, Seed};

/// The seed of a second ML-DSA-65 key, the one a rotation of the second half moves to.
const NEXT_PQ_SEED: u8 = 0x52;

#[test]
fn v108_activates_only_once_the_operators_ml_dsa_key_id_is_recorded() {
    let mut h = at_v107();
    let events = raw(&mut h, Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V108 }));
    assert_eq!(rejection(&events), "protocol V108 needs the operator's ML-DSA-65 key id recorded first");
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V107);

    let pq_key_id = harness_pq_public().key_id();
    let events = raw(&mut h, Command::Admin(set_pq(B256::ZERO)));
    assert_eq!(rejection(&events), "an ML-DSA-65 key id must be nonzero");
    // The operator cannot sign the id in: the node alone records it, from its config.
    let signed = Client { expires_at: h.ts + 60_000, ..Client::operator() }.admin(0, set_pq(pq_key_id));
    assert_eq!(rejection(&h.cmd(signed)), "the operator may not send this command");
    h.admin(set_pq(pq_key_id));
    assert_eq!(
        rejection(&raw(&mut h, Command::Admin(set_pq(pq_key_id)))),
        "the operator's ML-DSA-65 key id is already recorded"
    );
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V108 });
    assert_eq!(h.engine.operator().and_then(|operator| operator.pq_key_id), Some(pq_key_id));
}

#[test]
fn the_ml_dsa_key_id_pairs_only_with_the_operator_in_effect_and_no_rotation_pending() {
    let mut h = at_v107();
    let pq_key_id = harness_pq_public().key_id();
    let next = Client::new(0x66).account;
    let other = AdminCommand::SetOperatorPqKey { address: next, pq_key_id };
    let reason = rejection(&raw(&mut h, Command::Admin(other)));
    assert!(reason.starts_with("the ML-DSA-65 key id pairs with"), "{reason}");
    let events = h.operate(AdminCommand::RotateOperator { address: next, pq_key_id: None });
    assert_eq!(events.first(), Some(&Event::AdminApplied));
    let reason = rejection(&raw(&mut h, Command::Admin(set_pq(pq_key_id))));
    assert_eq!(reason, "an ML-DSA-65 key id is not recorded while a rotation is pending");
    assert_eq!(h.engine.operator().and_then(|operator| operator.pq_key_id), None);
}

#[test]
fn an_admin_command_needs_both_halves_of_the_operators_pair() {
    let mut h = at_v108();
    let command = AdminCommand::SetReduceOnly { market: Some(BTC), reduce_only: true };
    let operator = Client { expires_at: h.ts + 60_000, ..Client::operator() };

    // ECDSA alone is refused, and spends no nonce.
    assert_eq!(rejection(&h.cmd(operator.admin(0, command.clone()))), "invalid signature");
    assert_eq!(h.engine.next_request_nonce(operator.account), 0);
    // So are another ML-DSA-65 key's signature, the harness key's signature under another key, an altered
    // signature, and the harness key's signature over another command.
    let request = signed(&operator, 0, &command);
    let hash = digest(&operator, 0, &command);
    let other = next_pq_auth(hash);
    let swapped = PqAuth { public_key: harness_pq_public(), ..other.clone() };
    let mut bytes = request.auth.pq.clone().unwrap().signature.as_bytes().to_vec();
    bytes[7] ^= 0x20;
    let altered = PqAuth { signature: PqSignature::from_bytes(&bytes).unwrap(), ..request.auth.pq.clone().unwrap() };
    let elsewhere = harness_pq_auth(digest(&operator, 0, &AdminCommand::ClearNotice));
    for (what, pq) in
        [("another key", other), ("swapped", swapped), ("altered", altered), ("another command", elsewhere)]
    {
        let auth = RequestAuth { pq: Some(pq), ..request.auth.clone() };
        let req = AdminRequest { command: command.clone(), auth };
        assert_eq!(rejection(&h.cmd(Command::SignedAdmin(Box::new(req)))), "invalid signature", "{what}");
    }
    assert_eq!(h.engine.next_request_nonce(operator.account), 0);
    // Both halves apply, on the operator's next nonce.
    let events = h.cmd(Command::SignedAdmin(Box::new(request)));
    assert_eq!(events.first(), Some(&Event::AdminApplied), "{events:?}");
    assert_eq!(h.engine.next_request_nonce(operator.account), 1);
    assert!(h.engine.markets()[&BTC].reduce_only);
}

#[test]
fn before_the_id_an_admin_command_carrying_an_ml_dsa_part_is_refused() {
    let mut h = at_v107();
    let operator = Client { expires_at: h.ts + 60_000, ..Client::operator() };
    let command = AdminCommand::SetReduceOnly { market: Some(BTC), reduce_only: true };
    let events = h.cmd(Command::SignedAdmin(Box::new(signed(&operator, 0, &command))));
    assert_eq!(rejection(&events), "invalid signature", "a part no operator key names");
    assert_eq!(h.operate(command).first(), Some(&Event::AdminApplied));
}

#[test]
fn a_client_request_carrying_an_ml_dsa_part_is_refused_and_spends_no_nonce() {
    let mut h = at_v108();
    let client = Client { expires_at: h.ts + 60_000, ..Client::new(0x31) };
    let Command::CancelOrder { account, order_id, auth } = client.cancel(0, 9) else { unreachable!() };
    let mut auth = auth.expect("signed");
    let hash = eip712::cancel_hash(&client.domain, account, order_id, 0, client.expires_at);
    auth.pq = Some(harness_pq_auth(hash));
    let events = h.cmd(Command::CancelOrder { account, order_id, auth: Some(auth) });
    assert_eq!(events, vec![Event::OrderRejected { account, client_id: 0, reason: Reject::InvalidSignature }]);
    assert_eq!(h.engine.next_request_nonce(client.account), 0);
    // The same request with ECDSA alone passes its signature and spends the nonce.
    let events = h.cmd(client.cancel(0, 9));
    assert_eq!(events, vec![Event::OrderRejected { account, client_id: 0, reason: Reject::UnknownOrder }]);
    assert_eq!(h.engine.next_request_nonce(client.account), 1);

    // So is an eligibility declaration carrying one, which the same declaration with ECDSA alone passes.
    let policy = AccessPolicy { source: common::close_spread::source_key(), max_age_ms: 60_000 };
    h.admin(AdminCommand::SetAccessPolicy(policy));
    let declaration = |h: &mut Harness, pq: bool| {
        let (nonce, expires_at) = (h.engine.next_request_nonce(client.account), h.ts + 60_000);
        let class = EligibilityClass::Professional;
        let hash = eip712::eligibility_hash(&client.domain, client.account, class, nonce, expires_at);
        let signature = eip712::sign(&client.key, &hash);
        let auth = RequestAuth { nonce, expires_at, signature, pq: pq.then(|| harness_pq_auth(hash)) };
        let request = EligibilityRequest { account: client.account, class, auth };
        let evidence = common::close_spread::evidence(h, hash, Some(client.account), None);
        h.cmd(Command::AttestEligibility { request, evidence })
    };
    let refused = Event::EligibilityRejected { account, reason: Reject::InvalidSignature };
    assert_eq!(declaration(&mut h, true), [refused]);
    let attested = Event::EligibilityAttested { account, class: EligibilityClass::Professional };
    assert_eq!(declaration(&mut h, false), [attested]);
}

#[test]
fn a_rotation_names_the_pair_and_may_move_the_ml_dsa_half_alone() {
    let mut h = at_v108();
    let next_id = next_pq_public().key_id();
    let address = operator().address;
    for (pq_key_id, reason) in [
        (None, "an operator rotation names the new key's nonzero ML-DSA-65 key id"),
        (Some(B256::ZERO), "an operator rotation names the new key's nonzero ML-DSA-65 key id"),
        (
            Some(harness_pq_public().key_id()),
            "an operator rotation names a nonzero address and a key pair not already operating",
        ),
    ] {
        assert_eq!(rejection(&h.operate(AdminCommand::RotateOperator { address, pq_key_id })), reason);
    }
    // The same address with a new ML-DSA-65 key.
    assert_eq!(
        h.operate(AdminCommand::RotateOperator { address, pq_key_id: Some(next_id) }).first(),
        Some(&Event::AdminApplied)
    );
    let pending = h.engine.operator_bounds().rotation.expect("pending");
    assert_eq!((pending.address, pending.pq_key_id), (address, Some(next_id)), "the pending rotation carries the pair");

    // The old pair signs through the notice, and nothing after it; the new pair signs from then.
    h.advance(NOTICE_MS);
    let command = AdminCommand::SetReduceOnly { market: Some(BTC), reduce_only: true };
    let operator = Client { expires_at: h.ts + 60_000, ..Client::operator() };
    let nonce = h.engine.next_request_nonce(operator.account);
    assert_eq!(
        rejection(&h.cmd(Command::SignedAdmin(Box::new(signed(&operator, nonce, &command))))),
        "invalid signature"
    );
    assert_eq!(
        h.engine.operator().map(|operator| (operator.address, operator.pq_key_id)),
        Some((address, Some(next_id)))
    );
    let hash = digest(&operator, nonce, &command);
    let auth = RequestAuth { pq: Some(next_pq_auth(hash)), ..signed(&operator, nonce, &command).auth };
    let events = h.cmd(Command::SignedAdmin(Box::new(AdminRequest { command, auth })));
    assert_eq!(events.first(), Some(&Event::AdminApplied), "{events:?}");
}

#[test]
fn before_the_id_a_rotation_names_an_address_alone() {
    let mut h = at_v107();
    let events = h.operate(AdminCommand::RotateOperator {
        address: Client::new(0x55).account,
        pq_key_id: Some(next_pq_public().key_id()),
    });
    assert_eq!(
        rejection(&events),
        "an operator rotation names an ML-DSA-65 key id only once the operator's is recorded"
    );
}

#[test]
fn a_snapshot_across_the_activation_restores_the_pair_and_replays_to_the_same_roots() {
    let mut h = at_v107();
    let mut before: Engine = restore(&h.engine);
    assert_eq!(before.state_root(), h.engine.state_root());
    assert_eq!(before.operator().and_then(|operator| operator.pq_key_id), None);
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V108 });
    let mut after = restore(&h.engine);
    assert_eq!(after.state_root(), h.engine.state_root());
    assert_eq!(after.operator(), h.engine.operator());
    assert_eq!(after.operator().and_then(|operator| operator.pq_key_id), Some(harness_pq_public().key_id()));
    // The restored engine applies the next hybrid command as the original does.
    let mut restored = Harness { engine: after, log: h.log.clone(), ..Harness::empty() };
    restored.ts = h.ts;
    let command = AdminCommand::SetReduceOnly { market: Some(BTC), reduce_only: true };
    assert_eq!(h.operate(command.clone()), restored.operate(command));
    assert_eq!(h.engine.state_root(), restored.engine.state_root());
}

// ── Helpers ──

/// A signed harness at `V107`, with the markets listed and the house funded, rotation off.
pub(crate) fn at_v107() -> Harness {
    let mut h = common::genesis::node_genesis(ProtocolVersion::V107, common::start());
    common::close_spread::install_expect(&mut h, common::close_spread::ceilings());
    h.cmd(Command::HouseCapital { amount: f("100000000"), chain_ref: "genesis".into() });
    h
}

/// `at_v107`, then `V108` with the harness key's id recorded.
pub(crate) fn at_v108() -> Harness {
    let mut h = at_v107();
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V108 });
    assert_eq!(h.engine.protocol_version(), ProtocolVersion::V108);
    h
}

/// Applies `cmd` at the harness's time without the harness recording the ML-DSA-65 key id an activation needs.
pub(crate) fn raw(h: &mut Harness, cmd: Command) -> Vec<Event> {
    let sequenced = Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd };
    let events = h.engine.apply(&sequenced).expect("in sequence");
    h.log.push(sequenced);
    events
}

/// The reason an admin command was refused.
pub(crate) fn rejection(events: &[Event]) -> String {
    events
        .iter()
        .find_map(|event| match event {
            Event::AdminRejected { reason } => Some(reason.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no refusal in {events:?}"))
}

fn set_pq(pq_key_id: B256) -> AdminCommand {
    AdminCommand::SetOperatorPqKey { address: operator().address, pq_key_id }
}

/// The digest `signer` signs `command` over with `nonce`.
fn digest(signer: &Client, nonce: u64, command: &AdminCommand) -> B256 {
    eip712::admin_hash(&signer.domain, command, nonce, signer.expires_at)
}

/// `command` signed by `signer`'s ECDSA key and the harness's ML-DSA-65 key.
fn signed(signer: &Client, nonce: u64, command: &AdminCommand) -> AdminRequest {
    match signer.admin_hybrid(nonce, command.clone()) {
        Command::SignedAdmin(request) => *request,
        _ => unreachable!(),
    }
}

fn next_pq() -> ExpandedSigningKey<MlDsa65> {
    ExpandedSigningKey::from_seed(&Seed::from([NEXT_PQ_SEED; 32]))
}

fn next_pq_public() -> PqPublicKey {
    PqPublicKey::from_bytes(&next_pq().verifying_key().encode()).unwrap()
}

/// The second ML-DSA-65 key's signature over `digest`.
fn next_pq_auth(digest: B256) -> PqAuth {
    let signature = next_pq().sign_deterministic(&pq_message(digest), &[]).unwrap();
    PqAuth { public_key: next_pq_public(), signature: PqSignature::from_bytes(&signature.encode()).unwrap() }
}

/// `engine` through its encoding, as a snapshot holds it.
fn restore(engine: &Engine) -> Engine {
    serde_json::from_slice(&serde_json::to_vec(engine).unwrap()).unwrap()
}
