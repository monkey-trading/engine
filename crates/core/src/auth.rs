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
//! sub-account's nonce sequence (`sub_accounts`). From `V108` the operator's key is a hybrid pair: an admin command
//! carries the ECDSA signature and, under the ML-DSA-65 key whose id the log's `Operator` records, an ML-DSA-65
//! signature over the same digest (`hybrid`), and both must verify. A client request carrying an ML-DSA-65 part is
//! refused, since no account key has one yet.

use serde::{Deserialize, Serialize};

use crate::command::AdminCommand;
use crate::eip712::{self, B256, Eip712Domain, Signature};
use crate::engine::Engine;
use crate::event::Reject;
use crate::hybrid::{MlDsa65Verifier, PqAuth, PqVerifier};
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
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClientAuth {
    /// Anyone may act for any account. Development logs only, and only under the rules before access screening
    /// (`ProtocolVersion::supports_access`): `V24` and from `V26` every client request needs a signature whatever a log
    /// records here.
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
/// vault `vault` on chain `chain_id`. Recorded once, so a replay needs only the log. From `V108` it also
/// names its ML-DSA-65 key's id, the second half of the pair that signs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Operator {
    pub address: AccountId,
    pub chain_id: u64,
    pub vault: AccountId,
    /// From `V108`, keccak-256 of the operator's ML-DSA-65 public key, which every admin command's second
    /// signature must verify under. Left out of the encoding while absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq_key_id: Option<B256>,
}

/// A client's signature over a request, the account nonce the request uses, and the latest
/// sequenced time the request itself is accepted at. A limit or stop order it places rests until it
/// fills or is cancelled.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RequestAuth {
    pub nonce: u64,
    pub expires_at: Millis,
    pub signature: Signature,
    /// The ML-DSA-65 half of a hybrid signature over the same digest: from `V108` what an admin command needs
    /// beside `signature`, and what a client request may not carry. Left out of the encoding while absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq: Option<PqAuth>,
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
    /// - `InvalidSignature`: signed under `Unsigned`, a signature that recovers no key, or one carrying an
    ///   ML-DSA-65 part (see `RequestAuth::refuse_pq`)
    pub fn signer(
        &self,
        auth: Option<&RequestAuth>,
        hash: impl FnOnce(&Eip712Domain, &RequestAuth) -> B256,
    ) -> Result<Option<AccountId>, Reject> {
        auth.map(RequestAuth::refuse_pq).transpose()?;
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
    /// leaving the nonce and expiry to the caller: the ECDSA signature first, then, for an operator that
    /// names an ML-DSA-65 key id, the ML-DSA-65 signature over the same digest under the key with that id.
    /// Whether the second half is needed follows from the operator, never from the request.
    /// Error cases:
    /// - `InvalidSignature`: not signed by this operator's key, or over other content; for an operator naming
    ///   an ML-DSA-65 key id, no ML-DSA-65 part, or one that is not that key's over the same digest; for one
    ///   naming none, an ML-DSA-65 part
    pub fn check(&self, command: &AdminCommand, auth: &RequestAuth) -> Result<(), Reject> {
        self.check_with(&MlDsa65Verifier, command, auth)
    }

    /// `check` with `verifier` as the ML-DSA-65 check.
    /// Error cases:
    /// - see `check`
    pub(crate) fn check_with(
        &self,
        verifier: &impl PqVerifier,
        command: &AdminCommand,
        auth: &RequestAuth,
    ) -> Result<(), Reject> {
        let domain = eip712::domain(self.chain_id, self.vault);
        let hash = eip712::admin_hash(&domain, command, auth.nonce, auth.expires_at);
        if eip712::recover(&hash, &auth.signature) != Some(self.address) {
            return Err(Reject::InvalidSignature);
        }
        match (self.pq_key_id, &auth.pq) {
            (None, None) => Ok(()),
            (Some(key_id), Some(pq)) if pq.verifies_with(verifier, key_id, hash) => Ok(()),
            _ => Err(Reject::InvalidSignature),
        }
    }
}

impl RequestAuth {
    /// Refuses a client request that carries an ML-DSA-65 part: no account key has one, so the part can only be
    /// stripped or forged. Nothing changes and no nonce is spent.
    /// Error cases:
    /// - `InvalidSignature`: it carries one
    pub(crate) fn refuse_pq(&self) -> Result<(), Reject> {
        if self.pq.is_some() { Err(Reject::InvalidSignature) } else { Ok(()) }
    }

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
    ///   none, and spends no nonce; from `V88` neither is an account or owner whose address it is; a
    ///   request carrying an ML-DSA-65 part, which spends no nonce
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
        auth.refuse_pq()?;
        let signer = eip712::recover(&hash(auth), &auth.signature).ok_or(Reject::InvalidSignature)?;
        self.refuse_operator_signer(signer)?;
        if signer == account {
            self.spend_request(account, account, auth);
            return self.use_nonce(account, auth);
        }
        // From `V94` an owner signs for its sub-account in every scope, on the sub-account's own sequence, so
        // no request it signs for one of its accounts passes for another.
        if self.sub_accounts.get(&account).is_some_and(|sub| sub.owner == signer) {
            self.spend_request(account, account, auth);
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
                // In protocol version `V126` and later, the refusal first spends a token of the account's
                // session-key bucket, in the same way that a live key's request does.
                self.spend_request(account, signer, auth);
                self.use_nonce(signer, auth)?;
            }
            return Err(Reject::InvalidSignature);
        };
        // The key is registered, so the request spends its nonce even when the key's state or the
        // request's scope then refuses it: a captured request cannot replay across a revocation
        // and re-registration, exactly as an account-signed request behaves. In protocol version `V126` and
        // later, it first spends a token of the account's session-key bucket (`request_limits`).
        self.spend_request(account, signer, auth);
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
mod tests;
