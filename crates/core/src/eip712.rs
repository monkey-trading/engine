//! EIP-712 typed-data signatures: the domain, the request types clients and the operator sign, and
//! signer recovery.
//!
//! A client signs each order, cancel, withdrawal and notes request with its account key, as a wallet does
//! with `eth_signTypedData_v4`. The domain names the custody chain and vault, and each request carries
//! the account's next nonce and an expiry, so one signature authorises one request on one
//! deployment, accepted within a few minutes at most; an order it places then rests as usual. The
//! expiry is checked against sequenced time, which follows the host clock (see
//! `MAX_EXPIRY_AHEAD_MS`). Amounts and prices are `int128` in `Fixed`'s raw units (9 decimals);
//! `expiresAt` is milliseconds since the Unix epoch, the unit of sequenced time; sides and order
//! kinds are their JSON names. `crates/core/tests/fixtures/eip712.json` holds the
//! typed data and signatures of each client request type, and `examples/sign_request.rs` signs a request
//! body for the API. From protocol `V8` the operator signs admin commands under the same domain,
//! each as its JSON, with the operator's next nonce and an expiry; `engine admin` signs them.

pub use alloy_primitives::B256;
use alloy_primitives::{Address, FixedBytes, U256};
pub use alloy_sol_types::Eip712Domain;
use alloy_sol_types::SolStruct;
use k256::ecdsa::{RecoveryId, Signature as EcdsaSignature, SigningKey, VerifyingKey};
use k256::elliptic_curve::scalar::IsHigh;
use serde::Serialize;
use sha3::{Digest, Keccak256};

use crate::Fixed;
use crate::access::{AccessDeposit, EligibilityClass, Screening};
use crate::command::{
    AdminCommand, CloseAllRequest, CloseEntry, NotesRequest, OcoLeg, OcoRequest, OrderKind, OrderRequest,
    PositionLevelsRequest,
};
use crate::types::{AccountId, Millis, OrderId, Side};

mod sub_accounts;
pub use sub_accounts::{open_sub_account_hash, transfer_hash};

/// The domain name every request is signed under.
pub const DOMAIN_NAME: &str = "monkeytrading";
/// The version of the request types below, which `V3` signs under. A protocol version that
/// changes a request type adds new types under a new domain version and keeps these.
pub const DOMAIN_VERSION: &str = "1";

/// A 65-byte `r || s || v` secp256k1 signature with `v` in {27, 28}, as wallets return it.
pub type Signature = FixedBytes<65>;

/// The structs clients sign, named apart from the engine's own types.
mod typed;

/// The domain of the vault `vault` on chain `chain_id`.
pub fn domain(chain_id: u64, vault: AccountId) -> Eip712Domain {
    Eip712Domain::new(
        Some(DOMAIN_NAME.into()),
        Some(DOMAIN_VERSION.into()),
        Some(U256::from(chain_id)),
        Some(Address::from(vault.0)),
        None,
    )
}

/// The digest a client signs to place `req` with `nonce`, until `expires_at`: `OrderRequest`, from
/// `V79` `OrderWithLevels` when the order names a take profit or a stop loss, and from `V96` `OrderWithTrail`
/// when it names a trailing stop.
pub fn order_hash(domain: &Eip712Domain, req: &OrderRequest, nonce: u64, expires_at: Millis) -> B256 {
    // Every field is named, so a field added to `OrderRequest` fails to compile until it is signed.
    let OrderRequest {
        account,
        client_id,
        market,
        side,
        qty,
        kind,
        reduce_only,
        take_profit,
        stop_loss,
        trail_bps,
        guaranteed_stop,
        auth: _,
    } = req;
    let (kind, price, max_slippage_bps) = match *kind {
        OrderKind::Market { quoted, max_slippage_bps } => ("market", quoted, max_slippage_bps),
        OrderKind::Limit { price } => ("limit", price, None),
        OrderKind::Stop { price } => ("stop", price, None),
    };
    let order = typed::OrderRequest {
        account: Address::from(account.0),
        nonce,
        expiresAt: expires_at,
        clientId: *client_id,
        market: *market,
        side: side_name(*side).into(),
        qty: qty.raw(),
        kind: kind.into(),
        price: price.raw(),
        hasMaxSlippage: max_slippage_bps.is_some(),
        maxSlippageBps: max_slippage_bps.unwrap_or(0),
        reduceOnly: *reduce_only,
    };
    if take_profit.is_none() && stop_loss.is_none() && trail_bps.is_none() && !guaranteed_stop {
        return order.eip712_signing_hash(domain);
    }
    if *guaranteed_stop {
        return typed::OrderWithGuaranteedStop {
            account: order.account,
            nonce,
            expiresAt: expires_at,
            clientId: order.clientId,
            market: order.market,
            side: order.side,
            qty: order.qty,
            kind: order.kind,
            price: order.price,
            hasMaxSlippage: order.hasMaxSlippage,
            maxSlippageBps: order.maxSlippageBps,
            reduceOnly: order.reduceOnly,
            hasTakeProfit: take_profit.is_some(),
            takeProfit: take_profit.unwrap_or_default().raw(),
            hasStopLoss: stop_loss.is_some(),
            stopLoss: stop_loss.unwrap_or_default().raw(),
            guaranteedStop: true,
        }
        .eip712_signing_hash(domain);
    }
    if let Some(trail_bps) = trail_bps {
        return typed::OrderWithTrail {
            account: order.account,
            nonce,
            expiresAt: expires_at,
            clientId: order.clientId,
            market: order.market,
            side: order.side,
            qty: order.qty,
            kind: order.kind,
            price: order.price,
            hasMaxSlippage: order.hasMaxSlippage,
            maxSlippageBps: order.maxSlippageBps,
            reduceOnly: order.reduceOnly,
            hasTakeProfit: take_profit.is_some(),
            takeProfit: take_profit.unwrap_or_default().raw(),
            hasStopLoss: stop_loss.is_some(),
            stopLoss: stop_loss.unwrap_or_default().raw(),
            trailBps: *trail_bps,
        }
        .eip712_signing_hash(domain);
    }
    typed::OrderWithLevels {
        account: order.account,
        nonce,
        expiresAt: expires_at,
        clientId: order.clientId,
        market: order.market,
        side: order.side,
        qty: order.qty,
        kind: order.kind,
        price: order.price,
        hasMaxSlippage: order.hasMaxSlippage,
        maxSlippageBps: order.maxSlippageBps,
        reduceOnly: order.reduceOnly,
        hasTakeProfit: take_profit.is_some(),
        takeProfit: take_profit.unwrap_or_default().raw(),
        hasStopLoss: stop_loss.is_some(),
        stopLoss: stop_loss.unwrap_or_default().raw(),
    }
    .eip712_signing_hash(domain)
}

/// The digest a client signs to set the levels `req` names with `nonce`, until `expires_at`.
pub fn position_levels_hash(
    domain: &Eip712Domain,
    req: &PositionLevelsRequest,
    nonce: u64,
    expires_at: Millis,
) -> B256 {
    // Every field is named, so a field added to the request fails to compile until it is signed.
    let PositionLevelsRequest { account, market, take_profit, stop_loss, trail_bps, guaranteed_stop, auth: _ } = req;
    if *guaranteed_stop {
        return typed::SetPositionLevelsGuaranteed {
            account: Address::from(account.0),
            nonce,
            expiresAt: expires_at,
            market: *market,
            hasTakeProfit: take_profit.is_some(),
            takeProfit: take_profit.unwrap_or_default().raw(),
            hasStopLoss: stop_loss.is_some(),
            stopLoss: stop_loss.unwrap_or_default().raw(),
            guaranteedStop: true,
        }
        .eip712_signing_hash(domain);
    }
    if let Some(trail_bps) = trail_bps {
        return typed::SetPositionTrail {
            account: Address::from(account.0),
            nonce,
            expiresAt: expires_at,
            market: *market,
            hasTakeProfit: take_profit.is_some(),
            takeProfit: take_profit.unwrap_or_default().raw(),
            hasStopLoss: stop_loss.is_some(),
            stopLoss: stop_loss.unwrap_or_default().raw(),
            trailBps: *trail_bps,
        }
        .eip712_signing_hash(domain);
    }
    typed::SetPositionLevels {
        account: Address::from(account.0),
        nonce,
        expiresAt: expires_at,
        market: *market,
        hasTakeProfit: take_profit.is_some(),
        takeProfit: take_profit.unwrap_or_default().raw(),
        hasStopLoss: stop_loss.is_some(),
        stopLoss: stop_loss.unwrap_or_default().raw(),
    }
    .eip712_signing_hash(domain)
}

/// The digest a client signs to rest the pair `req` names with `nonce`, until `expires_at`.
pub fn oco_hash(domain: &Eip712Domain, req: &OcoRequest, nonce: u64, expires_at: Millis) -> B256 {
    // Every field is named, so a field added to either struct fails to compile until it is signed.
    let OcoRequest { account, legs, auth: _ } = req;
    let leg = |leg: &OcoLeg| {
        let OcoLeg { client_id, market, side, qty, kind, reduce_only } = leg;
        let (kind, price) = match *kind {
            OrderKind::Market { quoted, .. } => ("market", quoted),
            OrderKind::Limit { price } => ("limit", price),
            OrderKind::Stop { price } => ("stop", price),
        };
        typed::OcoLeg {
            clientId: *client_id,
            market: *market,
            side: side_name(*side).into(),
            qty: qty.raw(),
            kind: kind.into(),
            price: price.raw(),
            reduceOnly: *reduce_only,
        }
    };
    typed::OcoRequest {
        account: Address::from(account.0),
        nonce,
        expiresAt: expires_at,
        legs: [leg(&legs[0]), leg(&legs[1])],
    }
    .eip712_signing_hash(domain)
}

/// A side's name in a signed struct: its JSON name.
fn side_name(side: Side) -> &'static str {
    match side {
        Side::Buy => "buy",
        Side::Sell => "sell",
    }
}

/// The digest a client signs to cancel `order_id` with `nonce`, until `expires_at`.
pub fn cancel_hash(
    domain: &Eip712Domain,
    account: AccountId,
    order_id: OrderId,
    nonce: u64,
    expires_at: Millis,
) -> B256 {
    typed::CancelRequest { account: Address::from(account.0), nonce, expiresAt: expires_at, orderId: order_id }
        .eip712_signing_hash(domain)
}

/// The digest a client signs to cancel all its resting orders with `nonce`, until `expires_at`.
pub fn cancel_all_hash(domain: &Eip712Domain, account: AccountId, nonce: u64, expires_at: Millis) -> B256 {
    typed::CancelAllRequest { account: Address::from(account.0), nonce, expiresAt: expires_at }
        .eip712_signing_hash(domain)
}

/// The digest a client signs to close the positions `req` names with `nonce`, until `expires_at`.
pub fn close_all_hash(domain: &Eip712Domain, req: &CloseAllRequest, nonce: u64, expires_at: Millis) -> B256 {
    // Every field is named, so a field added to `CloseAllRequest` fails to compile until it is signed.
    let CloseAllRequest { account, closes, max_slippage_bps, auth: _ } = req;
    typed::CloseAllRequest {
        account: Address::from(account.0),
        nonce,
        expiresAt: expires_at,
        closes: closes
            .iter()
            .map(|CloseEntry { market, quoted }| typed::CloseEntry { market: *market, quoted: quoted.raw() })
            .collect(),
        hasMaxSlippage: max_slippage_bps.is_some(),
        maxSlippageBps: max_slippage_bps.unwrap_or(0),
    }
    .eip712_signing_hash(domain)
}

/// The digest a client signs to withdraw `amount` with `nonce`, until `expires_at`.
pub fn withdrawal_hash(
    domain: &Eip712Domain,
    account: AccountId,
    amount: Fixed,
    nonce: u64,
    expires_at: Millis,
) -> B256 {
    typed::WithdrawalRequest { account: Address::from(account.0), nonce, expiresAt: expires_at, amount: amount.raw() }
        .eip712_signing_hash(domain)
}

/// Returns the digest that an account signs to ask for its approval under `payout_nonce` to be signed again. The
/// request replaces the authorization that expires at `replaces_expires_at`, in Unix seconds. Zero names an approval
/// that was never signed. The digest carries no request nonce, so one signature is good for one reissue of one
/// authorization.
pub fn reissue_hash(domain: &Eip712Domain, account: AccountId, payout_nonce: u64, replaces_expires_at: u64) -> B256 {
    typed::ReissueRequest {
        account: Address::from(account.0),
        payoutNonce: payout_nonce,
        replacesExpiresAt: replaces_expires_at,
    }
    .eip712_signing_hash(domain)
}

/// The digest a client signs to subscribe `req.amount` to the senior notes with `nonce`, until `expires_at`.
pub fn notes_subscription_hash(domain: &Eip712Domain, req: &NotesRequest, nonce: u64, expires_at: Millis) -> B256 {
    let NotesRequest { account, amount, .. } = req;
    typed::SubscribeNotes { account: Address::from(account.0), nonce, expiresAt: expires_at, amount: amount.raw() }
        .eip712_signing_hash(domain)
}

/// The digest a client signs to redeem `req.amount` of its notes' claim, or with `req.whole` all of it, with
/// `nonce`, until `expires_at`.
pub fn notes_redemption_hash(domain: &Eip712Domain, req: &NotesRequest, nonce: u64, expires_at: Millis) -> B256 {
    let NotesRequest { account, amount, whole, auth: _ } = req;
    let account = Address::from(account.0);
    typed::RedeemNotes { account, nonce, expiresAt: expires_at, amount: amount.raw(), whole: *whole }
        .eip712_signing_hash(domain)
}

/// The digest the operator signs to apply `command` with `nonce`, until `expires_at`.
pub fn admin_hash(domain: &Eip712Domain, command: &AdminCommand, nonce: u64, expires_at: Millis) -> B256 {
    admin_request(command, nonce, expires_at).eip712_signing_hash(domain)
}

/// The two hashes `admin_hash` combines, as a hardware wallet signs typed data from them: the domain's separator
/// and the admin request's struct hash.
pub fn admin_typed_hashes(
    domain: &Eip712Domain,
    command: &AdminCommand,
    nonce: u64,
    expires_at: Millis,
) -> (B256, B256) {
    (domain.separator(), admin_request(command, nonce, expires_at).eip712_hash_struct())
}

/// The typed admin request the operator signs for `command`, with `nonce`, until `expires_at`.
fn admin_request(command: &AdminCommand, nonce: u64, expires_at: Millis) -> typed::AdminRequest {
    // The engine's own encoding is the canonical form: the signer and every replay encode the same
    // command with this code. Every field is a string, integer, list, or map, all of which
    // serde_json encodes.
    let command = serde_json::to_string(command).expect("admin commands serialise");
    typed::AdminRequest { nonce, expiresAt: expires_at, command }
}

/// The digest an account signs to register `session_key` for itself until `session_expires_at`,
/// with `nonce`, until `expires_at`.
pub fn session_key_registration_hash(
    domain: &Eip712Domain,
    account: AccountId,
    session_key: AccountId,
    session_expires_at: Millis,
    nonce: u64,
    expires_at: Millis,
) -> B256 {
    typed::RegisterSessionKey {
        account: Address::from(account.0),
        nonce,
        expiresAt: expires_at,
        sessionKey: Address::from(session_key.0),
        sessionExpiresAt: session_expires_at,
    }
    .eip712_signing_hash(domain)
}

/// The digest an account signs to revoke `session_key` for itself with `nonce`, until `expires_at`.
pub fn session_key_revocation_hash(
    domain: &Eip712Domain,
    account: AccountId,
    session_key: AccountId,
    nonce: u64,
    expires_at: Millis,
) -> B256 {
    typed::RevokeSessionKey {
        account: Address::from(account.0),
        nonce,
        expiresAt: expires_at,
        sessionKey: Address::from(session_key.0),
    }
    .eip712_signing_hash(domain)
}

/// The digest of the exact eligibility statement, bound to deployment, account, nonce and expiry.
pub fn eligibility_hash(
    domain: &Eip712Domain,
    account: AccountId,
    class: EligibilityClass,
    nonce: u64,
    expires_at: Millis,
) -> B256 {
    typed::EligibilityRequest {
        account: Address::from(account.0),
        nonce,
        expiresAt: expires_at,
        statement: class.statement().into(),
    }
    .eip712_signing_hash(domain)
}

/// Binds deposit screening to the complete canonical custody input.
pub fn deposit_screening_hash(deposit: &AccessDeposit) -> B256 {
    let bytes = serde_json::to_vec(deposit).expect("deposit inputs serialise");
    B256::from_slice(&Keccak256::digest(bytes))
}

/// The source's signed decision, bound to the same recorded deployment domain as client requests. A
/// decision with no `request_hash` leaves the field out of its canonical JSON.
pub fn screening_hash(domain: &Eip712Domain, screening: &Screening) -> B256 {
    #[derive(Serialize)]
    #[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
    struct Decision<'a> {
        source: AccountId,
        #[serde(skip_serializing_if = "Option::is_none")]
        request_hash: Option<B256>,
        observed_at: Millis,
        account: Option<AccountId>,
        payer: Option<AccountId>,
        jurisdiction: &'a crate::access::Jurisdiction,
        account_status: &'a crate::access::SanctionsStatus,
        payer_status: &'a crate::access::SanctionsStatus,
    }
    let Screening {
        source,
        request_hash,
        observed_at,
        account,
        payer,
        jurisdiction,
        account_status,
        payer_status,
        signature: _,
    } = screening;
    let decision = Decision {
        source: *source,
        request_hash: *request_hash,
        observed_at: *observed_at,
        account: *account,
        payer: *payer,
        jurisdiction,
        account_status,
        payer_status,
    };
    let decision = serde_json::to_string(&decision).expect("screening decisions serialise");
    typed::AccessScreening { decision }.eip712_signing_hash(domain)
}

/// The account whose key signed `hash`, or `None` when `signature` is malformed or recovers no key.
pub fn recover(hash: &B256, signature: &Signature) -> Option<AccountId> {
    let (ecdsa, recovery_id) = parse(signature)?;
    let key = VerifyingKey::recover_from_prehash(hash.as_slice(), &ecdsa, recovery_id).ok()?;
    Some(address(&key))
}

/// Whether `signature` has the form `recover` reads: an Ethereum recovery id, `r` and `s` in range and
/// `s` low. A well-formed signature may still recover no key, or another key than its signer's.
pub fn well_formed(signature: &Signature) -> bool {
    parse(signature).is_some()
}

/// `signature`'s scalars and recovery id, or `None` when it is not well formed (`well_formed`).
fn parse(signature: &Signature) -> Option<(EcdsaSignature, RecoveryId)> {
    let recovery_id = match signature[64] {
        v @ (27 | 28) => RecoveryId::from_byte(v - 27)?,
        _ => return None,
    };
    let ecdsa = EcdsaSignature::from_slice(&signature[..64]).ok()?;
    // The low-S rule: of the two signatures that differ only in the sign of `s`, only the low one
    // counts. Once the recovery succeeds, a full verification could refuse nothing else: it computes
    // `u1·G + u2·Q` for the recovered `Q`, which is the point `R` the recovery started from, whose
    // x-coordinate is `r`.
    if bool::from(ecdsa.s().is_high()) {
        return None;
    }
    Some((ecdsa, recovery_id))
}

/// The EVM address of `key`: the last 20 bytes of keccak-256 over the uncompressed point.
pub fn address(key: &VerifyingKey) -> AccountId {
    let point = key.to_sec1_point(false);
    let hash = Keccak256::digest(&point.as_bytes()[1..]);
    AccountId(hash[12..].try_into().expect("keccak-256 has 32 bytes"))
}

/// Signs `hash` with `key` in the form `recover` reads. For clients, tests, and the node's enclave
/// key; the engine only verifies.
pub fn sign(key: &SigningKey, hash: &B256) -> Signature {
    let (ecdsa, recovery_id) = key.sign_prehash_recoverable(hash.as_slice());
    let mut out = [0u8; 65];
    out[..64].copy_from_slice(&ecdsa.to_bytes());
    out[64] = 27 + recovery_id.to_byte();
    Signature::from(out)
}

mod multi;
pub use multi::multi_order_hash;

#[cfg(test)]
mod tests;
