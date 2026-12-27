//! The strike scenario's withdrawal: deposited, approved, covered by a checkpoint, aged past the challenge window and
//! paid on the vault, before any turn runs, so no log check holds it.

use std::time::Duration;

use alloy::primitives::{Address, U256};
use alloy::sol_types::SolCall;
use axum::http::StatusCode;
use engine_core::Fixed;
use engine_core::auth::RequestAuth;
use engine_core::command::WithdrawalRequest;
use engine_core::eip712;
use engine_core::types::{AccountId, Millis};
use k256::ecdsa::SigningKey;
use serde_json::{Value, json};

use super::super::super::chain::Chain;
use super::super::super::node::Node;
use super::artefacts::{Withdrawal, latestSeqCall, withdrawCall};
use crate::clock::Clock;
use crate::sequencer::SignedWithdrawal;
use crate::test_support::wait_for;

/// The withdrawal, in whole USDC.
const AMOUNT: i64 = 1_000;

/// A withdrawal the vault paid, or that its claim pays: the account, its approval's nonce, and the claim.
pub(in crate::custody::tests::election_scenario) struct Paid {
    pub account: Address,
    pub nonce: u64,
    pub claim: withdrawCall,
}

/// Deposits for a trader, has the node approve a withdrawal of `AMOUNT` and post a checkpoint covering it, moves the
/// chain and the node past the store's challenge window of `window` seconds, and claims the authorization the node
/// signs on the vault, which pays it.
pub(super) async fn pay(chain: &Chain, node: &mut Node, window: u64) -> Paid {
    let authorized = authorize(chain, node, window).await;
    claim(chain, &authorized).await;
    authorized
}

/// `pay`'s steps up to the authorization the node signs, unclaimed: the claim pays once sent (`claim`).
pub(in crate::custody::tests::election_scenario) async fn authorize(
    chain: &Chain,
    node: &mut Node,
    window: u64,
) -> Paid {
    let key = SigningKey::from_slice(&[0x7b; 32]).expect("a trader key");
    let account = eip712::address(key.verifying_key());
    super::super::super::operator_share::declare(node, &key).await;
    chain.fund(Some(Address::from(account.0)), U256::from(100_000_000_000u64)).await;
    // Past Anvil's finality lag, two epochs of 32 slots: only a final deposit is withdrawable.
    chain.rpc("anvil_mine", json!(["0x41"])).await;
    node.wait("the trader's deposit to finalise", move |e| e.withdrawable(account) >= Fixed::from_int(AMOUNT)).await;
    let nonce = approve(chain, node, &key).await;
    let approved = node.query(move |e| e.withdrawal_approval(account, nonce).map(|at| at.approved_seq)).await;
    let approved = approved.expect("the withdrawal is approved");
    wait_for("a checkpoint covering the approval", async {
        while chain.view(chain.vault, latestSeqCall {}).await < approved {
            super::super::tick(node, 1, 100).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    let past = chain.latest_timestamp().await + window + 1;
    chain.mine_at(past).await;
    // Past Anvil's finality lag, two epochs of 32 slots: the poster reports a claim on a checkpoint once it is final.
    chain.rpc("anvil_mine", json!(["0x41"])).await;
    node.advance_to((past as Millis) * 1000).await;
    let signed = wait_for("the approval's signature", async {
        loop {
            let payout = payout(node, account, nonce).await.unwrap_or_else(|| panic!("no payout {nonce}"));
            if !payout["withdrawal"].is_null() {
                break serde_json::from_value::<SignedWithdrawal>(payout["withdrawal"].clone()).expect("a payout");
            }
            super::super::tick(node, 1, 100).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    Paid { account: Address::from(account.0), nonce, claim: claim_of(&signed) }
}

/// Sends `authorized`'s claim to the vault, which pays it.
pub(in crate::custody::tests::election_scenario) async fn claim(chain: &Chain, authorized: &Paid) {
    let (account, claim) = (authorized.account, &authorized.claim);
    let before = chain.view(chain.usdc, super::artefacts::balanceOfCall { account }).await;
    let at = (chain.latest_timestamp().await + 1).max(claim.withdrawal.issuedAt);
    chain.next_block_at(at).await;
    chain.send(chain.accounts[1], chain.vault, claim.abi_encode()).await;
    let after = chain.view(chain.usdc, super::artefacts::balanceOfCall { account }).await;
    let units = crate::withdrawals::token_units(Fixed::from_int(AMOUNT)).expect("whole USDC");
    assert_eq!(after - before, units, "the vault paid the withdrawal");
}

/// Requests a withdrawal of `AMOUNT` on `node`, signed by `key`: the approval's nonce.
async fn approve(chain: &Chain, node: &Node, key: &SigningKey) -> u64 {
    let account = eip712::address(key.verifying_key());
    let nonce = node.query(move |engine| engine.next_request_nonce(account)).await;
    let expires_at = node.clock.now_ms() + 60_000;
    let amount = Fixed::from_int(AMOUNT);
    let domain = eip712::domain(31_337, AccountId(chain.vault.into()));
    let signature = eip712::sign(key, &eip712::withdrawal_hash(&domain, account, amount, nonce, expires_at));
    let request =
        WithdrawalRequest { account, amount, auth: Some(RequestAuth { nonce, expires_at, signature, pq: None }) };
    let (status, events) = node.post("/v1/withdrawals", serde_json::to_value(request).expect("a request")).await;
    assert_eq!(status, StatusCode::OK, "{events}");
    let approved = events.as_array().expect("events").iter().find(|event| event["type"] == "withdrawal_approved");
    approved.and_then(|event| event["nonce"].as_u64()).unwrap_or_else(|| panic!("no approval: {events}"))
}

/// The vault's `withdraw` call claiming `signed`.
fn claim_of(signed: &SignedWithdrawal) -> withdrawCall {
    let auth = signed.authorization.clone().expect("a typed authorization");
    withdrawCall {
        withdrawal: Withdrawal {
            account: Address::from(signed.account.0),
            amount: crate::withdrawals::token_units(signed.amount).expect("whole USDC"),
            nonce: signed.nonce,
            approvedSeq: signed.approved_seq.expect("the approval's seq"),
            signerEpoch: auth.signer_epoch,
            issuedAt: auth.issued_at,
            expiresAt: auth.expires_at,
        },
        checkpointSeq: auth.checkpoint_seq,
        siblings: auth.siblings.clone(),
        signature: hex::decode(signed.signature.trim_start_matches("0x")).expect("an ECDSA half").into(),
        pqSignature: crate::sequencer::withdrawal_scenario::rpc::pq_bytes(signed.pq_signature.as_deref())
            .expect("an ML-DSA-65 half")
            .into(),
    }
}

/// The vault's claim of the authorization `node` signs for `paid` now, if its payouts read lists one.
pub(super) async fn reissued(node: &Node, paid: &Paid) -> Option<withdrawCall> {
    let payout = payout(node, AccountId(paid.account.0.0), paid.nonce).await?;
    let signed = serde_json::from_value::<Option<SignedWithdrawal>>(payout["withdrawal"].clone()).expect("a payout");
    signed.as_ref().map(claim_of)
}

/// `account`'s unpaid approval `nonce`, as `node`'s payouts read answers, if it lists it.
async fn payout(node: &Node, account: AccountId, nonce: u64) -> Option<Value> {
    let (status, page) = node.get(&format!("/v1/accounts/{account}/payouts")).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let payouts = page["payouts"].as_array().cloned().unwrap_or_default();
    payouts.into_iter().find(|payout| payout["nonce"] == json!(nonce))
}
