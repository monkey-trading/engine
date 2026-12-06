//! The owner's signature for its sub-accounts: each account's own nonce sequence, no signature passing for
//! another account, session keys bound to the account they were registered for, and the operator key.

use engine_core::auth::RequestAuth;
use engine_core::command::{AdminCommand, Command, OrderKind, OrderRequest};
use engine_core::eip712;
use engine_core::event::{Event, Reject};
use engine_core::types::Side;

use crate::common::close_spread::evidence;
use crate::common::session_keys::register;
use crate::common::sub_accounts::{open, order_as, sub, trade, transfer};
use crate::common::{BTC, Client, f};
use crate::opened;

/// Whether `events` hold a fill for `account`.
fn filled(events: &[Event], account: engine_core::types::AccountId) -> bool {
    events.iter().any(|event| matches!(event, Event::Fill(fill) if fill.account == account))
}

/// The order rejection `events` hold, its reason.
fn order_refusal(events: &[Event]) -> Reject {
    events
        .iter()
        .find_map(|event| match event {
            Event::OrderRejected { reason, .. } => Some(reason.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("an order refusal: {events:?}"))
}

#[test]
fn the_owner_signs_for_each_sub_account_on_its_own_nonce_sequence() {
    let (mut h, owner, _) = opened();
    let (first, second) = (sub(&owner, 0), sub(&owner, 1));
    transfer(&mut h, &owner, owner.account, first, "5000");
    transfer(&mut h, &owner, owner.account, second, "5000");
    let owner_nonce = h.engine.next_request_nonce(owner.account);
    assert!(filled(&trade(&mut h, &owner, first, Side::Buy, "0.01", "100000"), first));
    assert!(filled(&trade(&mut h, &owner, first, Side::Buy, "0.01", "100000"), first));
    assert!(filled(&trade(&mut h, &owner, second, Side::Buy, "0.01", "100000"), second));
    assert_eq!(h.engine.next_request_nonce(first), 2, "the first sub-account's sequence holds its two orders");
    assert_eq!(h.engine.next_request_nonce(second), 1);
    assert_eq!(h.engine.next_request_nonce(owner.account), owner_nonce, "the owner's own sequence is untouched");
}

#[test]
fn a_signature_for_one_account_never_passes_for_another() {
    let (mut h, owner, _) = opened();
    let (first, second) = (sub(&owner, 0), sub(&owner, 1));
    transfer(&mut h, &owner, owner.account, first, "5000");
    transfer(&mut h, &owner, owner.account, second, "5000");
    // The owner signs an order for the first sub-account; the same signature, nonce and expiry naming the
    // second sub-account, or the owner's main account, recover another key and are refused.
    let request = |account| OrderRequest {
        account,
        client_id: 1,
        market: BTC,
        side: Side::Buy,
        qty: f("0.01"),
        kind: OrderKind::Market { quoted: f("100000"), max_slippage_bps: None },
        reduce_only: false,
        auth: None,
        take_profit: None,
        stop_loss: None,
        trail_bps: None,
        guaranteed_stop: false,
    };
    let (nonce, expires_at) = (h.engine.next_request_nonce(first), h.ts + 60_000);
    let hash = eip712::order_hash(&owner.domain, &request(first), nonce, expires_at);
    let auth = RequestAuth { nonce, expires_at, signature: eip712::sign(&owner.key, &hash), pq: None };
    for account in [second, owner.account] {
        let moved = OrderRequest { auth: Some(auth.clone()), ..request(account) };
        let ev = evidence(&h, hash, Some(owner.account), None);
        let events = h.cmd(Command::AccessOrder { request: moved, evidence: ev });
        assert_eq!(order_refusal(&events), Reject::InvalidSignature, "{account}");
    }
    assert_eq!(h.engine.next_request_nonce(second), 0, "nothing spent the second sub-account's nonce");
    let signed = OrderRequest { auth: Some(auth), ..request(first) };
    let ev = evidence(&h, hash, Some(owner.account), None);
    assert!(filled(&h.cmd(Command::AccessOrder { request: signed.clone(), evidence: ev.clone() }), first));
    // Replayed from the log, it is refused: its nonce is spent.
    let events = h.cmd(Command::AccessOrder { request: signed, evidence: ev });
    assert_eq!(order_refusal(&events), Reject::InvalidNonce { expected: nonce + 1 });
}

#[test]
fn another_wallet_cannot_sign_for_a_sub_account() {
    let (mut h, owner, other) = opened();
    let first = sub(&owner, 0);
    transfer(&mut h, &owner, owner.account, first, "5000");
    let events = order_as(&mut h, &other, first, BTC, Side::Buy, "0.01", "100000", owner.account);
    assert_eq!(order_refusal(&events), Reject::InvalidSignature);
}

#[test]
fn a_session_key_acts_only_for_the_account_it_was_registered_for() {
    let (mut h, owner, _) = opened();
    let first = sub(&owner, 0);
    transfer(&mut h, &owner, owner.account, first, "5000");
    let key = Client { expires_at: h.ts + 60_000, ..Client::new(0x31) };
    // The owner registers the key for the first sub-account, on that account's sequence.
    let mut registration = register(&h, &owner, &key, h.ts + 3_600_000);
    if let Command::RegisterSessionKey { account, auth, session_key, expires_at } = &mut registration {
        *account = first;
        let nonce = h.engine.next_request_nonce(first);
        let hash = eip712::session_key_registration_hash(
            &owner.domain,
            first,
            *session_key,
            *expires_at,
            nonce,
            owner.expires_at,
        );
        *auth = Some(RequestAuth {
            nonce,
            expires_at: owner.expires_at,
            signature: eip712::sign(&owner.key, &hash),
            pq: None,
        });
    }
    let events = h.cmd(registration);
    assert!(matches!(&events[..], [Event::SessionKeyRegistered { account, .. }] if *account == first), "{events:?}");
    assert!(filled(&order_as(&mut h, &key, first, BTC, Side::Buy, "0.01", "100000", owner.account), first));
    let events = order_as(&mut h, &key, owner.account, BTC, Side::Buy, "0.01", "100000", owner.account);
    assert_eq!(order_refusal(&events), Reject::InvalidSignature, "the key does not act for the main account");
    let events = order_as(&mut h, &key, sub(&owner, 1), BTC, Side::Buy, "0.01", "100000", owner.account);
    assert_eq!(order_refusal(&events), Reject::InvalidSignature, "nor for another sub-account");
    // A session key never opens or funds anything.
    let events = crate::common::sub_accounts::transfer_as(&mut h, &key, (first, owner.account), "10", owner.account);
    assert_eq!(crate::transfer_refusal(&events), Reject::SessionKeyScope);
}

#[test]
fn the_owner_cannot_be_its_sub_accounts_session_key() {
    let (mut h, owner, _) = opened();
    let first = sub(&owner, 0);
    let (nonce, expires_at) = (h.engine.next_request_nonce(first), h.ts + 60_000);
    let session_expires_at = h.ts + 3_600_000;
    let hash = eip712::session_key_registration_hash(
        &owner.domain,
        first,
        owner.account,
        session_expires_at,
        nonce,
        expires_at,
    );
    let auth = Some(RequestAuth { nonce, expires_at, signature: eip712::sign(&owner.key, &hash), pq: None });
    let events = h.cmd(Command::RegisterSessionKey {
        account: first,
        session_key: owner.account,
        expires_at: session_expires_at,
        auth,
    });
    assert!(matches!(&events[..], [Event::SessionKeyRejected { reason: Reject::InvalidSessionKey, .. }]), "{events:?}");
}

#[test]
fn the_operator_key_in_effect_signs_for_no_sub_account() {
    let (mut h, owner, _) = opened();
    let first = sub(&owner, 0);
    transfer(&mut h, &owner, owner.account, first, "5000");
    // The owner's key becomes the operator key in effect by a rotation, seven days on.
    h.operator_admin(AdminCommand::RotateOperator { address: owner.account, pq_key_id: None });
    h.advance(7 * 24 * 60 * 60 * 1000 + 1);
    h.price(BTC, "100000");
    assert_eq!(h.engine.operator().map(|operator| operator.address), Some(owner.account));
    let nonce = h.engine.next_request_nonce(first);
    let events = trade(&mut h, &owner, first, Side::Buy, "0.01", "100000");
    assert_eq!(order_refusal(&events), Reject::InvalidSignature);
    assert_eq!(h.engine.next_request_nonce(first), nonce, "the refusal spends nothing");
    assert!(matches!(open(&mut h, &owner, 2)[..], [Event::SubAccountRejected(_)]));
}
