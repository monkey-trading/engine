//! Logs each payout reissue request and decides its outcome. These rules apply in protocol version `V128` and later
//! (`LOGGED_REISSUES`).
//!
//! An approval's withdrawal authorization lasts 24 hours. The node never signs an expired authorization again by
//! itself. The approval's account asks for a new authorization with a signed reissue request instead. The request
//! names the approval by its payout nonce, and it names the expiry of the authorization it replaces. An approval that
//! was never signed has a replaced expiry of zero. Naming the replaced authorization makes one signature good for one
//! reissue.
//!
//! The engine stores each approval, but not the authorizations that the node signs for it. Those are separate entries
//! in the node's log. Each reissue command therefore carries the expiry of the approval's latest authorization as the
//! log holds it, or no expiry when the log holds none. A replay of the node's log checks that value against the log's
//! own authorizations, which the enclave signed. The engine decides the request from the value and from its own state.
//!
//! The engine rejects a reissue request for the first of these reasons that applies:
//! - the engine holds no approval for the account under the payout nonce (`Reject::UnknownPayout`);
//! - the request replaces an authorization other than the latest (`Reject::ReissueStale`);
//! - the latest authorization has not expired at the sequencer's timestamp (`Reject::AuthorizationUsable`).
//!
//! An authorization signed under an earlier signer epoch still counts as usable until it expires. The node signs each
//! such authorization again under the current signer epoch without a request.
//!
//! A request that passes those checks is screened and logged in full, as `Command::AccessReissue`. The engine queues
//! it when its screening passes, and the node then signs the approval again. A full request spends a token of its
//! account's own request bucket, in the same way that a signed request on its next nonce does. It contains no
//! signature, so nobody can send it again from the public log. Its acceptance changes no balance, so the engine needs
//! no signature to decide it.
//!
//! A request contains every field that the account signs. The engine computes the EIP-712 digest of those fields
//! itself (`Engine::reissue_digest`), under the domain of the chain and vault that the log records. The digest
//! therefore always matches the logged fields. Anyone who holds a signed request can compute its digest and find the
//! request in the log.
//!
//! A request that the engine rejects for one of the reasons above is logged as a compact record,
//! `Command::RefusedReissue`. So is a request over the node's own request bucket for the account. The engine decides
//! the record's reason from the reasons above, and then from the account's own request bucket. A compact record spends
//! the refusal allowance, in the same way as the compact records of other signed requests.
//!
//! The node decides some outcomes with nothing logged. It answers a copy of a queued request as queued. It rejects a
//! request for an approval that the vault has already paid, which the vault's used nonces prove. The module
//! documentation of the node's reissue route lists every such outcome.

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use crate::access::AccessEvidence;
use crate::eip712::reissue_hash;
use crate::engine::Engine;
use crate::event::{Event, Events, Reject};
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, Millis};

/// The first protocol version in which the engine logs and decides payout reissue requests.
pub const LOGGED_REISSUES: ProtocolVersion = ProtocolVersion::V128;

/// A signed request to sign an approval's withdrawal authorization again. It contains every field that the account
/// signs, and no signature.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ReissueRequest {
    /// The account whose approval the request names. Its own key signs the request.
    pub account: AccountId,
    /// The approval's payout nonce.
    pub nonce: u64,
    /// The expiry of the authorization that the request replaces, in Unix seconds. Zero names an approval that was
    /// never signed.
    pub replaces_expires_at: u64,
}

impl Engine {
    /// Returns whether the rules of `LOGGED_REISSUES` apply.
    fn logs_reissues(&self) -> bool {
        self.protocol_version >= LOGGED_REISSUES
    }

    /// Returns the EIP-712 digest that the account signs for `request` (`eip712::reissue_hash`), under the domain of the
    /// chain and vault that the log records (`Engine::access_domain`). The result is `None` while the log records no
    /// domain.
    pub fn reissue_digest(&self, request: &ReissueRequest) -> Option<B256> {
        let domain = self.access_domain()?;
        Some(reissue_hash(&domain, request.account, request.nonce, request.replaces_expires_at))
    }

    /// Returns the reason to reject `request` that the engine's approvals and the latest authorization give at `now`.
    /// `latest` is the expiry of the approval's latest authorization as the log holds it, in Unix seconds, or `None`
    /// when the log holds none. The reasons are these, in order:
    /// - the engine holds no approval for the account under the request's payout nonce;
    /// - the request replaces an expiry other than `latest`, or other than zero when `latest` is `None`;
    /// - the latest authorization has not expired at `now`, counted in whole seconds.
    ///
    /// The result is `None` when none of them applies.
    pub fn reissue_standing(&self, request: &ReissueRequest, latest: Option<u64>, now: Millis) -> Option<Reject> {
        if self.withdrawal_approval(request.account, request.nonce).is_none() {
            return Some(Reject::UnknownPayout);
        }
        let current = latest.unwrap_or(0);
        if request.replaces_expires_at != current {
            return Some(Reject::ReissueStale { current });
        }
        // The engine rounds `now` down to whole seconds, and a time before 1970 counts as zero. The authorization is
        // usable while that number of seconds is less than its expiry. The node counts in the same way.
        let seconds = u64::try_from(now.div_euclid(1_000)).unwrap_or(0);
        latest.filter(|&expires_at| seconds < expires_at).map(|expires_at| Reject::AuthorizationUsable { expires_at })
    }

    /// Returns the reason that the engine finds at `now` to reject a compact record of `request`, whose approval's
    /// latest authorization expires at `latest`. The reason is the one `reissue_standing` gives. Otherwise it is an
    /// empty own request bucket of a credited account. The result is `None` when the engine finds no reason.
    pub fn reissue_verdict(&self, request: &ReissueRequest, latest: Option<u64>, now: Millis) -> Option<Reject> {
        if let Some(reason) = self.reissue_standing(request, latest, now) {
            return Some(reason);
        }
        let account = request.account;
        self.stands_credited(account).then(|| self.bucket_refusal(account, true, now)).flatten()
    }

    /// Applies a reissue request logged in full, with its screening `evidence`. The request first spends a token of its
    /// account's own request bucket. The engine then queues it, or rejects it for the reason that `reissue_standing`
    /// gives or that its screening gives. In protocol versions up to `V127`, the engine rejects the request with no
    /// reason and changes nothing.
    pub(crate) fn access_reissue(
        &mut self,
        request: &ReissueRequest,
        latest: Option<u64>,
        evidence: &AccessEvidence,
        events: &mut Events,
    ) {
        let ReissueRequest { account, nonce, .. } = *request;
        if !self.logs_reissues() {
            events.push(Event::ReissueRefused { account, nonce, reason: None });
            return;
        }
        if self.stands_credited(account) {
            self.spend_bucket(account, true);
        }
        let now = self.now;
        // Screening rejects every request while the log records no domain. The zero digest then decides nothing.
        let digest = self.reissue_digest(request).unwrap_or_default();
        let reason = self.reissue_standing(request, latest, now).or_else(|| {
            let refusal = self.client_screening_refusal(account, digest, evidence, now);
            refusal.map(|reason| Reject::Access { reason })
        });
        events.push(match reason {
            Some(reason) => Event::ReissueRefused { account, nonce, reason: Some(reason) },
            None => Event::ReissueQueued { account, nonce },
        });
    }

    /// Applies a compact record of a reissue request. The engine logs the reason that it finds for the record, or no
    /// reason, and spends a token of the refusal allowance. In protocol versions up to `V127`, the engine finds no
    /// reason and spends nothing.
    pub(crate) fn refuse_reissue(&mut self, request: &ReissueRequest, latest: Option<u64>, events: &mut Events) {
        let ReissueRequest { account, nonce, .. } = *request;
        let reason = if self.logs_reissues() { self.reissue_verdict(request, latest, self.now) } else { None };
        if self.logs_reissues() {
            self.spend_refusal(account);
        }
        events.push(Event::ReissueRefused { account, nonce, reason });
    }
}
