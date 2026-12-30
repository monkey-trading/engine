//! Sub-accounts, from `V94`, through the API: an owner opens them and moves cash between its accounts on its
//! wallet's signature, signs for each on the sub-account's own nonce sequence, is screened for it as itself, and
//! is refused a sub-account's withdrawal before anything reaches the log.

use engine_core::command::AdminCommand;
use engine_core::sub_accounts::{OpenSubAccountRequest, SubAccountFactory, TransferRequest};

use super::levels::{levels, market, of_type, order};
use super::*;
use crate::clock::Clock;

/// A factory from the shared derivation vectors.
pub(super) fn factory() -> SubAccountFactory {
    SubAccountFactory {
        factory: "0x5FbDB2315678afecb367f032d93F642f64180aa3".parse().unwrap(),
        init_code_hash: "0xa84f59ff415cd4ee28ad880ae68a3f84d45f5f088c8b28d956e63c5d0ed38b27".parse().unwrap(),
    }
}

/// The next request nonce of `account`.
async fn next_nonce(node: &Node, account: AccountId) -> u64 {
    node.state.query(move |engine| engine.next_request_nonce(account)).await.unwrap()
}

/// `owner`'s signed request to open its sub-account `index`, through the route.
pub(super) async fn open(node: &Node, owner: &SigningKey, index: u8) -> (StatusCode, Value) {
    let account = eip712::address(owner.verifying_key());
    let (nonce, expires_at) = (next_nonce(node, account).await, node.clock.now_ms() + 60_000);
    let hash = eip712::open_sub_account_hash(&eip712::domain(31_337, VAULT), account, index, nonce, expires_at);
    let auth = RequestAuth { nonce, expires_at, signature: eip712::sign(owner, &hash), pq: None };
    node.post("/v1/sub-accounts", json!(OpenSubAccountRequest { account, index, auth })).await
}

/// `signer`'s signed transfer of `amount` from `from` to `to`, on `from`'s nonce, through the route.
pub(super) async fn transfer(
    node: &Node,
    signer: &SigningKey,
    from: AccountId,
    to: AccountId,
    amount: &str,
) -> (StatusCode, Value) {
    let (nonce, expires_at, amount) =
        (next_nonce(node, from).await, node.clock.now_ms() + 60_000, amount.parse().unwrap());
    let hash = eip712::transfer_hash(&eip712::domain(31_337, VAULT), from, to, amount, nonce, expires_at);
    let auth = RequestAuth { nonce, expires_at, signature: eip712::sign(signer, &hash), pq: None };
    node.post("/v1/transfers", json!(TransferRequest { account: from, to, amount, auth })).await
}

/// `signer`'s signed market buy of 0.01 BTC for `account`, on the nonce sequence of `sequence`, through the
/// order route.
async fn buy(node: &Node, signer: &SigningKey, account: AccountId, sequence: AccountId) -> (StatusCode, Value) {
    let (nonce, expires_at) = (next_nonce(node, sequence).await, node.clock.now_ms() + 60_000);
    let mut request = OrderRequest {
        account,
        client_id: nonce,
        market: 1,
        side: Side::Buy,
        qty: "0.01".parse().unwrap(),
        kind: market("100000"),
        reduce_only: false,
        take_profit: None,
        stop_loss: None,
        trail_bps: None,
        auth: None,
        guaranteed_stop: false,
    };
    let hash = eip712::order_hash(&eip712::domain(31_337, VAULT), &request, nonce, expires_at);
    request.auth = Some(RequestAuth { nonce, expires_at, signature: eip712::sign(signer, &hash), pq: None });
    node.post("/v1/orders", json!(request)).await
}

/// The commands in `node`'s log `matches` selects.
fn logged(node: &Node, matches: impl Fn(&Command) -> bool) -> usize {
    node.entries().iter().filter(|entry| matches!(entry, LogEntry::Command(c) if matches(&c.sequenced.cmd))).count()
}

#[tokio::test]
async fn an_owner_opens_sub_accounts_and_moves_cash_between_its_accounts() {
    let node = Node::start("sub-accounts-open", true).await;
    let (owner, stranger) = (key(0x81), key(0x82));
    let (id, stranger_id) = (eip712::address(owner.verifying_key()), eip712::address(stranger.verifying_key()));
    node.onboard(&owner).await;

    // With no factory recorded, an opening reaches the log, and the engine rejects it, using its nonce.
    let (status, events) = open(&node, &owner, 0).await;
    assert_eq!(
        (status, &events[0]["reason"]["kind"]),
        (StatusCode::OK, &json!("sub_accounts_unavailable")),
        "{events}"
    );
    assert_eq!(logged(&node, |cmd| matches!(cmd, Command::AccessOpenSubAccount { .. })), 1);
    let recorded = node.state.submit(Command::Admin(AdminCommand::SetSubAccountFactory(factory()))).await.unwrap();
    assert_eq!(recorded, [Event::AdminApplied]);

    let (status, events) = open(&node, &owner, 0).await;
    let sub = factory().address(id, 0);
    let opened = json!([{ "type": "sub_account_opened", "account": id, "sub_account": sub, "index": 0 }]);
    assert_eq!((status, events), (StatusCode::OK, opened));
    let read = node.get(&format!("/v1/accounts/{id}")).await;
    assert_eq!(read["sub_accounts"], json!([{ "index": 0, "account": sub }]), "{read}");

    let (status, events) = transfer(&node, &owner, id, sub, "2500").await;
    assert_eq!(status, StatusCode::OK, "{events}");
    let moved = json!([
        { "type": "funds_transferred", "account": id, "to": sub, "amount": "2500" },
        { "type": "funds_received", "account": sub, "from": id, "amount": "2500" },
    ]);
    assert_eq!(events, moved);
    let read = node.get(&format!("/v1/accounts/{sub}")).await;
    assert_eq!(
        (read["balance"].as_str(), &read["sub_account_of"]),
        (Some("2500"), &json!({ "owner": id, "index": 0 }))
    );

    // A transfer to another wallet reaches the log, and the engine rejects it. One another wallet signs never does.
    let before = logged(&node, |cmd| matches!(cmd, Command::AccessTransferFunds { .. }));
    let (status, events) = transfer(&node, &owner, sub, stranger_id, "10").await;
    assert_eq!((status, &events[0]["reason"]["kind"]), (StatusCode::OK, &json!("transfer_target")), "{events}");
    assert_eq!(transfer(&node, &stranger, sub, id, "10").await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(logged(&node, |cmd| matches!(cmd, Command::AccessTransferFunds { .. })), before + 1);
    // A sub-account cannot open one: the engine rejects its request in the log.
    let (nonce, expires_at) = (next_nonce(&node, sub).await, node.clock.now_ms() + 60_000);
    let hash = eip712::open_sub_account_hash(&eip712::domain(31_337, VAULT), sub, 0, nonce, expires_at);
    let auth = RequestAuth { nonce, expires_at, signature: eip712::sign(&owner, &hash), pq: None };
    let (status, events) =
        node.post("/v1/sub-accounts", json!(OpenSubAccountRequest { account: sub, index: 0, auth })).await;
    assert_eq!((status, &events[0]["reason"]["kind"]), (StatusCode::OK, &json!("sub_account_refused")), "{events}");
}

#[tokio::test]
async fn a_sub_accounts_request_runs_on_its_owners_signature_and_screening_and_its_withdrawal_is_refused() {
    let node = Node::start("sub-accounts-auth", true).await;
    let (owner, stranger, session) = (key(0x83), key(0x84), key(0x85));
    let id = eip712::address(owner.verifying_key());
    node.onboard(&owner).await;
    node.state.submit(Command::Admin(AdminCommand::SetSubAccountFactory(factory()))).await.unwrap();
    assert_eq!(open(&node, &owner, 0).await.0, StatusCode::OK);
    let sub = factory().address(id, 0);
    assert_eq!(transfer(&node, &owner, id, sub, "5000").await.0, StatusCode::OK);

    // The owner signs for the sub-account on its sequence, and the source is asked about the owner.
    node.forget_decisions();
    let screened = node.source.lock().unwrap().requests.len();
    let (status, events) = buy(&node, &owner, sub, sub).await;
    assert_eq!((status, of_type(&events, "fill").len()), (StatusCode::OK, 1), "{events}");
    let requests = node.source.lock().unwrap().requests.clone();
    assert_eq!(requests.get(screened), Some(&json!({ "account": id, "payer": null, "peer": "127.0.0.1" })));
    assert_eq!(node.get(&format!("/v1/accounts/{sub}/nonce")).await["next_nonce"], 1);
    let stranger_id = eip712::address(stranger.verifying_key());
    assert_eq!(buy(&node, &stranger, sub, stranger_id).await.0, StatusCode::UNAUTHORIZED);

    // A withdrawal the owner signs for the sub-account reaches the log, and the engine rejects it.
    let before = logged(&node, |cmd| matches!(cmd, Command::AccessWithdraw { .. }));
    let (nonce, expires_at) = (next_nonce(&node, sub).await, node.clock.now_ms() + 60_000);
    let amount = "100".parse().unwrap();
    let hash = eip712::withdrawal_hash(&eip712::domain(31_337, VAULT), sub, amount, nonce, expires_at);
    let auth = Some(RequestAuth { nonce, expires_at, signature: eip712::sign(&owner, &hash), pq: None });
    let (status, events) = node.post("/v1/withdrawals", json!(WithdrawalRequest { account: sub, amount, auth })).await;
    let rejected = of_type(&events, "withdrawal_rejected");
    assert_eq!((status, &rejected[0]["reason"]["kind"]), (StatusCode::OK, &json!("sub_account_refused")), "{events}");
    assert_eq!(logged(&node, |cmd| matches!(cmd, Command::AccessWithdraw { .. })), before + 1);

    // A session key the owner registers for the sub-account trades for it alone.
    let expires_at = node.clock.now_ms() + 60_000;
    let nonce = next_nonce(&node, sub).await;
    let session_id = eip712::address(session.verifying_key());
    let hash = eip712::session_key_registration_hash(
        &eip712::domain(31_337, VAULT),
        sub,
        session_id,
        NOW + 3_600_000,
        nonce,
        expires_at,
    );
    let auth = RequestAuth { nonce, expires_at, signature: eip712::sign(&owner, &hash), pq: None };
    let body = json!({ "account": sub, "session_key": session_id, "expires_at": NOW + 3_600_000, "auth": auth });
    let (status, events) = node.post("/v1/session-keys", body).await;
    assert_eq!(status, StatusCode::OK, "{events}");
    let (status, events) = buy(&node, &session, sub, session_id).await;
    assert_eq!((status, of_type(&events, "fill").len()), (StatusCode::OK, 1), "{events}");
    assert_eq!(buy(&node, &session, id, session_id).await.0, StatusCode::UNAUTHORIZED);
    let (status, events) = order(&node, &owner, 1, Side::Buy, "0.01", market("100000"), levels(None, None)).await;
    assert_eq!((status, of_type(&events, "fill").len()), (StatusCode::OK, 1), "the owner's own account: {events}");
}

#[tokio::test]
async fn a_mock_deposit_to_a_sub_account_is_screened_as_its_owner_and_credits_on_the_first_request() {
    let node = Node::start("sub-accounts-dev-deposit", true).await;
    let owner = key(0x86);
    let id = eip712::address(owner.verifying_key());
    node.onboard(&owner).await;
    node.state.submit(Command::Admin(AdminCommand::SetSubAccountFactory(factory()))).await.unwrap();
    assert_eq!(open(&node, &owner, 0).await.0, StatusCode::OK);
    let sub = factory().address(id, 0);

    let screened = node.source.lock().unwrap().requests.len();
    let (status, events) = node.post("/v1/dev/deposit", json!({ "account": sub, "amount": "700" })).await;
    assert_eq!(status, StatusCode::OK, "{events}");
    assert_eq!(events[0]["type"], "deposited", "{events}");
    let requests = node.source.lock().unwrap().requests.clone();
    assert_eq!(requests.len(), screened + 1, "{requests:?}");
    let asked = &requests[screened];
    assert_eq!((&asked["account"], &asked["payer"], &asked["peer"]), (&json!(id), &json!(sub), &Value::Null));
    let read = node.get(&format!("/v1/accounts/{sub}")).await;
    assert_eq!(read["balance"], "700", "{read}");
}

pub(super) mod standing;
