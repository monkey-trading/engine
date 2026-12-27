//! Sub-account harness: the access-screened `V94` setup with a factory recorded, and the owner-signed,
//! screened requests the sub-account tests sequence.

use engine_core::auth::RequestAuth;
use engine_core::command::{AdminCommand, Command, OrderKind, OrderRequest, WithdrawalRequest};
use engine_core::eip712::{self, B256};
use engine_core::event::Event;
use engine_core::protocol::ProtocolVersion;
use engine_core::sub_accounts::{OpenSubAccountRequest, SubAccountFactory, TransferRequest};
use engine_core::types::{AccountId, MarketId, Side};

use crate::common::close_spread::evidence;
use crate::common::session_keys::funded_at;
use crate::common::{Client, Harness, f};

/// A factory from the shared derivation vectors (`tests/fixtures/sub_accounts.json`).
pub fn factory() -> SubAccountFactory {
    SubAccountFactory {
        factory: "0x5FbDB2315678afecb367f032d93F642f64180aa3".parse().expect("an address"),
        init_code_hash: "0xa84f59ff415cd4ee28ad880ae68a3f84d45f5f088c8b28d956e63c5d0ed38b27".parse().expect("a hash"),
    }
}

/// `funded_at(V94)` with `factory()` recorded: client 1 declared and holding 100000, BTC at 100000, and
/// a second key, client 7, that holds nothing.
pub fn harness() -> (Harness, Client, Client) {
    let (mut h, owner, other) = funded_at(ProtocolVersion::V94);
    h.admin(AdminCommand::SetSubAccountFactory(factory()));
    (h, owner, other)
}

/// The address of `owner`'s sub-account `index` under `factory()`.
pub fn sub(owner: &Client, index: u8) -> AccountId {
    factory().address(owner.account, index)
}

/// `signer`'s signed, screened request to open `account`'s sub-account `index`, on `account`'s next nonce,
/// with evidence naming `screened`.
pub fn open_as(h: &mut Harness, signer: &Client, account: AccountId, index: u8, screened: AccountId) -> Vec<Event> {
    let nonce = h.engine.next_request_nonce(account);
    let expires_at = h.ts + 60_000;
    let hash = eip712::open_sub_account_hash(&signer.domain, account, index, nonce, expires_at);
    let request = OpenSubAccountRequest { account, index, auth: auth(signer, hash, nonce, expires_at) };
    let ev = evidence(h, hash, Some(screened), None);
    h.cmd(Command::AccessOpenSubAccount { request, evidence: ev })
}

/// The owner opens its sub-account `index`.
pub fn open(h: &mut Harness, owner: &Client, index: u8) -> Vec<Event> {
    open_as(h, owner, owner.account, index, owner.account)
}

/// `signer`'s signed, screened transfer of `amount` from `from` to `to`, with evidence naming `screened`.
pub fn transfer_as(
    h: &mut Harness,
    signer: &Client,
    (from, to): (AccountId, AccountId),
    amount: &str,
    screened: AccountId,
) -> Vec<Event> {
    let nonce = h.engine.next_request_nonce(nonce_account(h, signer, from));
    let expires_at = h.ts + 60_000;
    let hash = eip712::transfer_hash(&signer.domain, from, to, f(amount), nonce, expires_at);
    let request = TransferRequest { account: from, to, amount: f(amount), auth: auth(signer, hash, nonce, expires_at) };
    let ev = evidence(h, hash, Some(screened), None);
    h.cmd(Command::AccessTransferFunds { request, evidence: ev })
}

/// The owner moves `amount` from `from` to `to`.
pub fn transfer(h: &mut Harness, owner: &Client, from: AccountId, to: AccountId, amount: &str) -> Vec<Event> {
    transfer_as(h, owner, (from, to), amount, owner.account)
}

/// `signer`'s signed, screened market order for `account`, with evidence naming `screened`.
#[allow(clippy::too_many_arguments)]
pub fn order_as(
    h: &mut Harness,
    signer: &Client,
    account: AccountId,
    market: MarketId,
    side: Side,
    qty: &str,
    quoted: &str,
    screened: AccountId,
) -> Vec<Event> {
    let kind = OrderKind::Market { quoted: f(quoted), max_slippage_bps: None };
    kind_as(h, signer, (account, market, side, qty), kind, screened)
}

/// `owner`'s signed, screened limit order for its account `account`, in `market` at `price`.
pub fn rest_for(
    h: &mut Harness,
    owner: &Client,
    account: AccountId,
    (market, side, qty): (MarketId, Side, &str),
    price: &str,
) -> Vec<Event> {
    kind_as(h, owner, (account, market, side, qty), OrderKind::Limit { price: f(price) }, owner.account)
}

/// `signer`'s signed, screened order of `kind` for `account`, with evidence naming `screened`.
fn kind_as(
    h: &mut Harness,
    signer: &Client,
    (account, market, side, qty): (AccountId, MarketId, Side, &str),
    kind: OrderKind,
    screened: AccountId,
) -> Vec<Event> {
    let request = OrderRequest {
        account,
        client_id: 7,
        market,
        side,
        qty: f(qty),
        kind,
        reduce_only: false,
        auth: None,
        take_profit: None,
        stop_loss: None,
        trail_bps: None,
        guaranteed_stop: false,
    };
    place_as(h, signer, request, screened)
}

/// `signer`'s signed, screened `request`, on the nonce sequence its account uses, with evidence naming `screened`.
pub fn place_as(h: &mut Harness, signer: &Client, mut request: OrderRequest, screened: AccountId) -> Vec<Event> {
    let nonce = h.engine.next_request_nonce(nonce_account(h, signer, request.account));
    let expires_at = h.ts + 60_000;
    let hash = eip712::order_hash(&signer.domain, &request, nonce, expires_at);
    request.auth = Some(auth(signer, hash, nonce, expires_at));
    let ev = evidence(h, hash, Some(screened), None);
    h.cmd(Command::AccessOrder { request, evidence: ev })
}

/// The owner's market order for its account `account`.
pub fn trade(h: &mut Harness, owner: &Client, account: AccountId, side: Side, qty: &str, quoted: &str) -> Vec<Event> {
    order_as(h, owner, account, crate::common::BTC, side, qty, quoted, owner.account)
}

/// `signer`'s signed, screened withdrawal of `amount` for `account`, with evidence naming `screened`.
pub fn withdraw_as(
    h: &mut Harness,
    signer: &Client,
    account: AccountId,
    amount: &str,
    screened: AccountId,
) -> Vec<Event> {
    let nonce = h.engine.next_request_nonce(nonce_account(h, signer, account));
    let expires_at = h.ts + 60_000;
    let hash = eip712::withdrawal_hash(&signer.domain, account, f(amount), nonce, expires_at);
    let request = WithdrawalRequest { account, amount: f(amount), auth: Some(auth(signer, hash, nonce, expires_at)) };
    let ev = evidence(h, hash, Some(screened), None);
    h.cmd(Command::AccessWithdraw { request, evidence: ev, payout_available: true })
}

/// The nonce sequence a request `signer` signs for `account` uses: the account's own when the signer is the
/// account or its owner, and the signer's when it is a session key.
fn nonce_account(h: &Harness, signer: &Client, account: AccountId) -> AccountId {
    let owns = h.engine.sub_account(account).is_some_and(|sub| sub.owner == signer.account);
    if signer.account == account || owns { account } else { signer.account }
}

/// `signer`'s signature over `hash` with `nonce` and `expires_at`.
fn auth(signer: &Client, hash: B256, nonce: u64, expires_at: i64) -> RequestAuth {
    RequestAuth { nonce, expires_at, signature: eip712::sign(&signer.key, &hash), pq: None }
}
