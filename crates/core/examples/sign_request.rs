//! Signs a client request for the node API, as a client holding the account key does.
//!
//! ```text
//! SIGNER_KEY=<private key> cargo run -p engine-core --example sign_request -- \
//!     <chain id> <vault> <nonce> <expires at> \
//!     <order|oco|cancel|cancel_all|close_all|multi_order|position_levels|withdrawal|notes_subscription|notes_redemption|
//!     eligibility|session_key_registration|session_key_revocation> \
//!     '<body>'
//! ```
//!
//! The account's private key comes from `SIGNER_KEY`, never the command line, where other users
//! could read it. `<body>` is the unsigned JSON body of `POST /v1/orders`, `/v1/orders/oco`, `/v1/orders/cancel`,
//! `/v1/orders/cancel-all`, `/v1/positions/close-all`, `/v1/positions/levels`, `/v1/withdrawals`,
//! `/v1/notes/subscribe`, `/v1/notes/redeem`, `/v1/eligibility`, or
//! `POST` or `DELETE /v1/session-keys`; the output is that body with its `auth` added. The nonce is
//! the signer's `next_nonce` from `GET /v1/accounts/{address}/nonce`, and the key's own for a request
//! a session key signs. `<expires at>` is the latest time, in milliseconds since the
//! Unix epoch, the request may execute at; the engine refuses one more than five minutes ahead
//! (`MAX_EXPIRY_AHEAD_MS`). Run on a request from `tests/fixtures/eip712.json`, it prints that
//! request's signature; a wallet signing the request's typed data with `eth_signTypedData_v4` prints
//! the same.

use alloy_primitives::hex;
use anyhow::{Context, anyhow, bail};
use engine_core::access::EligibilityClass;
use engine_core::auth::RequestAuth;
use engine_core::command::{
    CancelAllRequest, CancelRequest, CloseAllRequest, MultiOrderRequest, NotesRequest, OcoRequest, OrderRequest,
    PositionLevelsRequest, WithdrawalRequest,
};
use engine_core::eip712::{
    self, cancel_all_hash, cancel_hash, close_all_hash, eligibility_hash, multi_order_hash, notes_redemption_hash,
    notes_subscription_hash, oco_hash, order_hash, position_levels_hash, session_key_registration_hash,
    session_key_revocation_hash, withdrawal_hash,
};
use engine_core::types::{AccountId, Millis};
use k256::ecdsa::SigningKey;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EligibilityBody {
    account: AccountId,
    class: EligibilityClass,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionKeyRegistrationBody {
    account: AccountId,
    session_key: AccountId,
    expires_at: Millis,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionKeyRevocationBody {
    account: AccountId,
    session_key: AccountId,
}

/// Prints the signed body.
/// Error cases:
/// - `SIGNER_KEY` is unset or not a secp256k1 private key
/// - the wrong number of arguments, or one that does not parse
/// - a body that is not a request of the named kind
fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [chain_id, vault, nonce, expires_at, kind, body] = args.as_slice() else {
        bail!(
            "usage: SIGNER_KEY=<private key> sign_request <chain id> <vault> <nonce> <expires at> \
             <order|cancel|cancel_all|close_all|multi_order|position_levels|withdrawal|notes_subscription|notes_redemption|\
             eligibility|session_key_registration|session_key_revocation> <body>"
        );
    };
    let key = std::env::var("SIGNER_KEY").context("SIGNER_KEY")?;
    let key = SigningKey::from_slice(&hex::decode(key).context("SIGNER_KEY")?)
        .map_err(|_| anyhow!("SIGNER_KEY is not a secp256k1 private key"))?;
    let domain = eip712::domain(chain_id.parse().context("chain id")?, vault.parse().context("vault")?);
    let nonce: u64 = nonce.parse().context("nonce")?;
    let expires_at: Millis = expires_at.parse().context("expires at")?;
    let mut body: Value = serde_json::from_str(body).context("body")?;
    let hash = match kind.as_str() {
        "eligibility" => {
            let declaration: EligibilityBody = serde_json::from_value(body.clone())?;
            eligibility_hash(&domain, declaration.account, declaration.class, nonce, expires_at)
        }
        "order" => order_hash(&domain, &serde_json::from_value::<OrderRequest>(body.clone())?, nonce, expires_at),
        "oco" => oco_hash(&domain, &serde_json::from_value::<OcoRequest>(body.clone())?, nonce, expires_at),
        "cancel" => {
            let cancel: CancelRequest = serde_json::from_value(body.clone())?;
            cancel_hash(&domain, cancel.account, cancel.order_id, nonce, expires_at)
        }
        "cancel_all" => {
            let cancel: CancelAllRequest = serde_json::from_value(body.clone())?;
            cancel_all_hash(&domain, cancel.account, nonce, expires_at)
        }
        "multi_order" => {
            multi_order_hash(&domain, &serde_json::from_value::<MultiOrderRequest>(body.clone())?, nonce, expires_at)
        }
        "close_all" => {
            close_all_hash(&domain, &serde_json::from_value::<CloseAllRequest>(body.clone())?, nonce, expires_at)
        }
        "position_levels" => {
            let levels: PositionLevelsRequest = serde_json::from_value(body.clone())?;
            position_levels_hash(&domain, &levels, nonce, expires_at)
        }
        "withdrawal" => {
            let withdrawal: WithdrawalRequest = serde_json::from_value(body.clone())?;
            withdrawal_hash(&domain, withdrawal.account, withdrawal.amount, nonce, expires_at)
        }
        "notes_subscription" => {
            notes_subscription_hash(&domain, &serde_json::from_value::<NotesRequest>(body.clone())?, nonce, expires_at)
        }
        "notes_redemption" => {
            notes_redemption_hash(&domain, &serde_json::from_value::<NotesRequest>(body.clone())?, nonce, expires_at)
        }
        "session_key_registration" => {
            let key: SessionKeyRegistrationBody = serde_json::from_value(body.clone())?;
            session_key_registration_hash(&domain, key.account, key.session_key, key.expires_at, nonce, expires_at)
        }
        "session_key_revocation" => {
            let key: SessionKeyRevocationBody = serde_json::from_value(body.clone())?;
            session_key_revocation_hash(&domain, key.account, key.session_key, nonce, expires_at)
        }
        other => bail!(
            "unknown request kind {other:?}; expected order, oco, cancel, cancel_all, close_all, multi_order, position_levels, \
             withdrawal, notes_subscription, notes_redemption, eligibility, session_key_registration, or \
             session_key_revocation"
        ),
    };
    body["auth"] =
        serde_json::to_value(RequestAuth { nonce, expires_at, signature: eip712::sign(&key, &hash), pq: None })?;
    println!("{body}");
    Ok(())
}
