//! Who may act for an account, and who may change the rules. From protocol `V3`, every order,
//! cancel, and withdrawal is authorised as the log's `ClientAuth` records: under `Eip712`, by the
//! account's signature over the request, the account's next nonce, and an expiry the request has
//! not passed, so a replay of the log proves each request was the account's and ran in time. `V2`
//! logs, and dev logs that record `Unsigned`, accept unsigned requests. From `V8`, the operator
//! signs admin commands the same way, with the key the log's `Operator` records. From `V41`, an
//! account's registered session key may sign orders and cancels within its expiry, on the key's
//! own nonce sequence; a revoked or expired key and a key signing a withdrawal refuse with their
//! own rejections, and any registration or revocation not signed by the account key refuses as an
//! invalid signature (see `session_keys`). Under `V24` and from `V26`, the rule sets that screen
//! access, every client request needs a signature under the domain the log records, also in a dev log
//! that records `Unsigned`. From `V94`, an owner's key signs every request for its sub-account, on the
//! sub-account's nonce sequence (`sub_accounts`).

use serde::{Deserialize, Serialize};

use crate::command::AdminCommand;
use crate::eip712::{self, B256, Eip712Domain, Signature};
use crate::engine::Engine;
use crate::event::Reject;
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, Millis};

/// How far past the sequenced time a signed request's expiry may lie: five minutes. The engine
/// refuses a request with a later expiry and uses its nonce, so clients must sign short-lived
/// requests; the expiry a client signs is what caps how long the host, which controls the network,
/// can hold a captured request before delivering it. Five minutes leaves time to confirm in a
/// wallet and room for a clock a few minutes off. The cap holds only as far as sequenced time
/// tracks real time: it follows the host clock, which nothing yet bounds (the sequencer's
/// trusted-time TODO).
pub const MAX_EXPIRY_AHEAD_MS: Millis = 5 * 60 * 1000;

/// How a log authorises client requests from `V3`. Recorded once, so a replay needs only the log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClientAuth {
    /// Anyone may act for any account. Development logs only.
    Unsigned,
    /// Each request carries the account's EIP-712 signature under the domain of `vault` on
    /// `chain_id`, the account's next nonce, and an expiry.
    Eip712 { chain_id: u64, vault: AccountId },
}

/// What a client request may do, which decides whether a session key may sign it: from `V41`, a
/// registered, unexpired session key may sign `Trade` requests only; `Funds` requests refuse it as
/// out of scope, and `Keys` requests (registrations and revocations) never admit one, so a session
/// key cannot widen its own scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RequestScope {
    Trade,
    Funds,
    Keys,
}

/// The key that signs admin commands from `V8`, by its address, and the domain it signs under: the
/// vault `vault` on chain `chain_id`. Recorded once, so a replay needs only the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Operator {
    pub address: AccountId,
    pub chain_id: u64,
    pub vault: AccountId,
}

/// A client's signature over a request, the account nonce the request uses, and the latest
/// sequenced time the request itself is accepted at. A limit or stop order it places rests until it
/// fills or is cancelled.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestAuth {
    pub nonce: u64,
    pub expires_at: Millis,
    pub signature: Signature,
}

impl ClientAuth {
    /// The domain requests are signed under, or `None` when they are unsigned.
    pub fn domain(&self) -> Option<Eip712Domain> {
        match self {
            ClientAuth::Unsigned => None,
            ClientAuth::Eip712 { chain_id, vault } => Some(eip712::domain(*chain_id, *vault)),
        }
    }

    /// Who signed a request under these rules, leaving its nonce and expiry to the caller: no one for
    /// an unsigned request under `Unsigned`, and under `Eip712` the key its signature recovers to,
    /// which may act for an account only if it is the account's own or, from `V41`, a session key of
    /// it. `hash` gives the digest the request signs under a domain with its nonce and expiry.
    /// Error cases:
    /// - `MissingSignature`: unsigned under `Eip712`
    /// - `InvalidSignature`: signed under `Unsigned`, or a signature that recovers no key
    pub fn signer(
        &self,
        auth: Option<&RequestAuth>,
        hash: impl FnOnce(&Eip712Domain, &RequestAuth) -> B256,
    ) -> Result<Option<AccountId>, Reject> {
        match (self.domain(), auth) {
            (None, None) => Ok(None),
            (Some(_), None) => Err(Reject::MissingSignature),
            (Some(domain), Some(auth)) => {
                eip712::recover(&hash(&domain, auth), &auth.signature).map(Some).ok_or(Reject::InvalidSignature)
            }
            (None, Some(_)) => Err(Reject::InvalidSignature),
        }
    }
}

impl Operator {
    /// Checks `auth` carries this operator's signature over `command` with its nonce and expiry,
    /// leaving the nonce and expiry to the caller.
    /// Error cases:
    /// - `InvalidSignature`: not signed by this operator's key, or over other content
    pub fn check(&self, command: &AdminCommand, auth: &RequestAuth) -> Result<(), Reject> {
        let domain = eip712::domain(self.chain_id, self.vault);
        let hash = eip712::admin_hash(&domain, command, auth.nonce, auth.expires_at);
        match eip712::recover(&hash, &auth.signature) {
            Some(signer) if signer == self.address => Ok(()),
            _ => Err(Reject::InvalidSignature),
        }
    }
}

impl RequestAuth {
    /// Checks the request may execute at sequenced time `now`.
    /// Error cases:
    /// - `Expired`: `now` is past `expires_at`
    /// - `ExpiryTooFar`: `expires_at` is more than `MAX_EXPIRY_AHEAD_MS` past `now`
    pub fn check_expiry(&self, now: Millis) -> Result<(), Reject> {
        let latest = now.saturating_add(MAX_EXPIRY_AHEAD_MS);
        if now > self.expires_at {
            Err(Reject::Expired { expires_at: self.expires_at })
        } else if self.expires_at > latest {
            Err(Reject::ExpiryTooFar { latest })
        } else {
            Ok(())
        }
    }
}

impl Engine {
    /// Checks a client request may act for `account` under the rules in force, and uses its nonce
    /// when it is signed. Nothing changes when the signature or nonce fails. A request that passes
    /// both uses its nonce even if it is then refused, for its expiry or by the engine, so it
    /// cannot be replayed from the log once it would succeed. From `V41`, under a signature-based
    /// ruleset, a request signed by a registered, unexpired session key is accepted for
    /// [`RequestScope::Trade`] under the key's own nonce sequence; `Funds` and `Keys` requests and
    /// dead keys refuse with their own rejections.
    /// Error cases:
    /// - `MissingSignature` or `InvalidSignature`: see `ClientAuth::signer`
    /// - `InvalidNonce`: a nonce other than the signer's next
    /// - `Expired` or `ExpiryTooFar`: see `RequestAuth::check_expiry`
    /// - `SessionKeyRevoked` or `SessionKeyExpired`: a session key the account revoked, or one past
    ///   its registration's expiry
    /// - `SessionKeyScope`: a session key signed a `Funds` request
    pub(crate) fn authorise(
        &mut self,
        account: AccountId,
        auth: Option<&RequestAuth>,
        scope: RequestScope,
        hash: impl FnOnce(&Eip712Domain, &RequestAuth) -> B256,
    ) -> Result<(), Reject> {
        if self.protocol_version.supports_access() {
            let domain = self.access_domain().ok_or(Reject::InvalidSignature)?;
            let auth = auth.ok_or(Reject::MissingSignature)?;
            return self.authorise_signer(account, auth, scope, |auth| hash(&domain, auth));
        }
        const ORIGINAL: ClientAuth = ClientAuth::Unsigned;
        let rules = if self.protocol_version >= ProtocolVersion::V3 {
            // `ActivateProtocol` refuses `V3` until client auth is recorded.
            self.client_auth.as_ref().expect("client auth is recorded before V3")
        } else {
            &ORIGINAL
        };
        match (rules.domain(), auth) {
            (None, None) => Ok(()),
            (Some(_), None) => Err(Reject::MissingSignature),
            (Some(domain), Some(auth)) => self.authorise_signer(account, auth, scope, |a| hash(&domain, a)),
            (None, Some(_)) => Err(Reject::InvalidSignature),
        }
    }

    /// Uses `signer`'s next nonce if the request carries it, then checks the request's expiry.
    /// Error cases:
    /// - `InvalidNonce`: a nonce other than `signer`'s next; nothing changes
    /// - `Expired` or `ExpiryTooFar`: see `RequestAuth::check_expiry`; the nonce is used
    pub(crate) fn use_nonce(&mut self, signer: AccountId, auth: &RequestAuth) -> Result<(), Reject> {
        let expected = self.next_request_nonce(signer);
        if auth.nonce != expected {
            return Err(Reject::InvalidNonce { expected });
        }
        // One nonce per request: 2^64 requests from one signer cannot happen.
        self.request_nonces.insert(signer, expected + 1);
        auth.check_expiry(self.now)
    }

    /// From `V88`, refuses a client request `signer` signed while it is the operator key in effect, for
    /// any account, its own included: the operator's nonce sequence is the admin channel's.
    /// Error cases:
    /// - `InvalidSignature`: from `V88`, `signer` is the operator key in effect
    pub(crate) fn refuse_operator_signer(&self, signer: AccountId) -> Result<(), Reject> {
        if self.protocol_version >= ProtocolVersion::V88
            && self.operator.is_some_and(|operator| operator.address == signer)
        {
            return Err(Reject::InvalidSignature);
        }
        Ok(())
    }

    /// Checks a signed request's signature names `account`, from `V94` its owner if it is a
    /// sub-account, or a session key of `account` allowed by `scope`, and uses the nonce of the
    /// signer, or of the sub-account its owner signs for. A request a registered session key signs
    /// spends the key's nonce even when the key's state or the request's scope then refuses it,
    /// exactly as an account-signed request a refusal cannot replay behaves.
    /// Error cases:
    /// - `InvalidSignature`: not signed by `account`, its owner, or, from `V41`, one of its session
    ///   keys within `scope`; from `V75` a session key whose address is the operator key in effect is
    ///   none, and spends no nonce; from `V88` neither is an account or owner whose address it is
    /// - the rejections of `use_nonce`
    /// - `SessionKeyRevoked` or `SessionKeyExpired`: the key's state refuses it
    /// - `SessionKeyScope`: a live session key signed a `Funds` request
    fn authorise_signer(
        &mut self,
        account: AccountId,
        auth: &RequestAuth,
        scope: RequestScope,
        hash: impl FnOnce(&RequestAuth) -> B256,
    ) -> Result<(), Reject> {
        let signer = eip712::recover(&hash(auth), &auth.signature).ok_or(Reject::InvalidSignature)?;
        self.refuse_operator_signer(signer)?;
        if signer == account {
            return self.use_nonce(account, auth);
        }
        // From `V94` an owner signs for its sub-account in every scope, on the sub-account's own sequence, so
        // no request it signs for one of its accounts passes for another.
        if self.sub_accounts.get(&account).is_some_and(|sub| sub.owner == signer) {
            return self.use_nonce(account, auth);
        }
        if scope == RequestScope::Keys || self.protocol_version < ProtocolVersion::V41 {
            return Err(Reject::InvalidSignature);
        }
        // From `V75` the operator key in effect is no session key, though it was registered as one
        // before it became the operator's: its sequence is the admin channel's.
        let operator_key = self.protocol_version >= ProtocolVersion::V75
            && self.operator.is_some_and(|operator| operator.address == signer);
        let registered = self.session_keys.get(&account).and_then(|keys| keys.keys.get(&signer)).copied();
        let Some(key) = registered.filter(|_| !operator_key) else {
            // A signer that has spent request nonces before — a pruned session key — keeps its
            // replay protection after pruning: the refusal still spends its nonce, so a captured
            // request cannot replay once the key is re-registered. The operator's sequence is
            // the admin channel's, never a session key's, and is never spent here.
            if self.protocol_version >= ProtocolVersion::V41
                && self.operator.is_none_or(|operator| operator.address != signer)
                && self.request_nonces.contains_key(&signer)
            {
                self.use_nonce(signer, auth)?;
            }
            return Err(Reject::InvalidSignature);
        };
        // The key is registered, so the request spends its nonce even when the key's state or the
        // request's scope then refuses it: a captured request cannot replay across a revocation
        // and re-registration, exactly as an account-signed request behaves.
        self.use_nonce(signer, auth)?;
        if key.revoked {
            return Err(Reject::SessionKeyRevoked);
        }
        if self.now > key.expires_at {
            return Err(Reject::SessionKeyExpired { expires_at: key.expires_at });
        }
        if scope == RequestScope::Funds {
            return Err(Reject::SessionKeyScope);
        }
        Ok(())
    }

    /// Checks an admin command is signed by the operator the log records, and uses the operator's
    /// nonce, as `authorise` does for a client request.
    /// Error cases:
    /// - `InvalidSignature`: see `Operator::check`
    /// - `InvalidNonce`, `Expired`, or `ExpiryTooFar`: see `use_nonce`
    pub(crate) fn authorise_admin(&mut self, command: &AdminCommand, auth: &RequestAuth) -> Result<(), Reject> {
        // `ActivateProtocol` refuses `V8` until the operator is recorded, and callers check `V8`.
        let operator = self.operator.expect("the operator is recorded before V8");
        operator.check(command, auth)?;
        self.use_nonce(operator.address, auth)
    }
}

/// The reason an admin command fails its signature, nonce, or expiry check.
pub(crate) fn auth_failure(reject: &Reject) -> String {
    match reject {
        Reject::InvalidSignature => "invalid signature".into(),
        Reject::InvalidNonce { expected } => format!("invalid nonce: expected {expected}"),
        Reject::Expired { expires_at } => format!("expired at {expires_at}"),
        Reject::ExpiryTooFar { latest } => format!("expiry after the latest allowed, {latest}"),
        // `authorise_admin` refuses only for the reasons above.
        other => serde_json::to_string(other).expect("rejections serialise"),
    }
}

#[cfg(test)]
mod tests {
    use k256::ecdsa::SigningKey;

    use super::*;

    /// Under `Eip712` a request names the key its signature recovers to, the account's or any other,
    /// and a signature that recovers none or a missing one is refused; under `Unsigned` only an
    /// unsigned request passes, naming no one.
    #[test]
    fn a_requests_signer_is_the_key_its_signature_recovers_to() {
        let signed = ClientAuth::Eip712 { chain_id: 1, vault: AccountId([7; 20]) };
        let hash = |domain: &Eip712Domain, auth: &RequestAuth| {
            eip712::cancel_hash(domain, AccountId([1; 20]), 3, auth.nonce, auth.expires_at)
        };
        let key = SigningKey::from_slice(&[0x11; 32]).expect("a valid scalar");
        let unsigned = RequestAuth { nonce: 4, expires_at: 10, signature: Signature::ZERO };
        let domain = signed.domain().expect("signed rules have a domain");
        let auth = RequestAuth { signature: eip712::sign(&key, &hash(&domain, &unsigned)), ..unsigned.clone() };
        assert_eq!(signed.signer(Some(&auth), hash), Ok(Some(eip712::address(key.verifying_key()))));
        let other = RequestAuth { nonce: 5, ..auth.clone() };
        let recovered = signed.signer(Some(&other), hash).expect("a well-formed signature recovers a key");
        assert_ne!(recovered, Some(eip712::address(key.verifying_key())), "over another digest, another key");
        assert_eq!(signed.signer(None, hash), Err(Reject::MissingSignature));
        assert_eq!(signed.signer(Some(&unsigned), hash), Err(Reject::InvalidSignature));
        assert_eq!(ClientAuth::Unsigned.signer(None, hash), Ok(None));
        assert_eq!(ClientAuth::Unsigned.signer(Some(&auth), hash), Err(Reject::InvalidSignature));
    }
}
