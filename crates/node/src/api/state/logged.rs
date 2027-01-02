//! Admits a signed request whose signature is checked, in protocol version `V126` and later
//! (`engine_core::request_limits`). The API logs the request in full, or logs a compact record of its refusal. Past the
//! refusal allowance, it logs nothing.
//!
//! The engine's verdict decides the refusals that its state settles. These are a nonce other than the next, an account
//! never credited, and session keys before a declaration. The API's own buckets decide the rate and fresh-account
//! refusals, since they count each request when it arrives. The engine rejects such a record only while its own bucket
//! is also empty.

use std::net::IpAddr;
use std::time::Duration;

use engine_core::Engine;
use engine_core::auth::RequestAuth;
use engine_core::eip712::B256;
use engine_core::event::{Event, Reject};
use engine_core::request_limits::{LOGGED_REFUSALS, RefusedRequest, RequestKind};
use engine_core::types::{AccountId, Millis};
use tokio::sync::oneshot;
use tracing::debug;

use super::{Admitted, BeforeCredit};
use crate::api::{ApiError, ApiState};
use crate::sequencer::{self, Refused};

/// A signed request whose signature the API has checked.
pub(super) struct Signed {
    pub(super) account: AccountId,
    pub(super) signer: AccountId,
    pub(super) auth: RequestAuth,
    pub(super) kind: RequestKind,
    /// The digest the signature covers.
    pub(super) digest: B256,
    /// Whether a session key's signature may stand in for the account's.
    pub(super) session: bool,
}

/// What the sequencer's engine says of a signed request.
struct View {
    /// The reason the engine's nonces, credits and declarations give to reject a compact record of the request, if
    /// any (`Engine::standing_refusal`).
    refusal: Option<Reject>,
    /// The wait until a compact refusal fits the refusal allowance.
    refusal_wait_ms: u64,
    /// The wait until a compact refusal fits the part of the allowance that accounts share.
    shared_wait_ms: u64,
    /// Whether the signer is the account's key or its owner's, a session key the account registered, or neither.
    signer: SignerRole,
    /// The account whose standing the request reads. That is its owner for a sub-account, or else the account.
    standing: AccountId,
    /// Whether the standing account has been credited.
    credited: bool,
    /// Whether the account was never credited and has a deposit pending.
    paid: bool,
    /// The seq of the last command that the engine applied, or `None` before genesis.
    last_seq: Option<u64>,
}

/// What the API does with a signed request. It logs the request in full, logs its compact refusal, or answers it with
/// nothing logged once the refusal allowance is spent.
enum Outcome {
    Full,
    Record,
    Past { wait_ms: u64 },
}

impl Outcome {
    /// Returns a compact refusal, or no entry when the refusal allowance needs `wait_ms` more.
    fn refused(wait_ms: u64) -> Self {
        match wait_ms {
            0 => Outcome::Record,
            wait_ms => Outcome::Past { wait_ms },
        }
    }
}

/// The role of the key that signed a request.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SignerRole {
    /// The account's own key, or its owner's for a sub-account.
    Own,
    /// A session key that the account registered.
    SessionKey,
    /// A key that is not the account's own key, not its owner's key for a sub-account, and not a session key that the
    /// account registered.
    Unknown,
}

impl View {
    /// Returns the view at `now` of a signed request, or `None` while the log runs protocol version `V125` or earlier.
    fn read(
        engine: &Engine,
        account: AccountId,
        signer: AccountId,
        nonce: u64,
        kind: RequestKind,
        now: Millis,
    ) -> Option<Self> {
        if engine.protocol_version() < LOGGED_REFUSALS {
            return None;
        }
        let now = now.max(engine.now());
        let owner = engine.sub_account(account).map(|sub| sub.owner);
        let role = if signer == account || owner == Some(signer) {
            SignerRole::Own
        } else if engine.session_key(account, signer).is_some() {
            SignerRole::SessionKey
        } else {
            SignerRole::Unknown
        };
        let standing = engine.standing_account(account);
        let credited = engine.accounts().contains_key(&standing);
        // A declaration ends the paid budgets' exemption, as before `V126` (`ApiState::admit_signed`).
        let declared = engine.eligibility(standing).is_some();
        Some(View {
            refusal: engine.standing_refusal(account, signer, nonce, kind),
            refusal_wait_ms: engine.refusal_wait_ms(account, now),
            shared_wait_ms: engine.shared_refusal_wait_ms(account, now),
            signer: role,
            standing,
            credited,
            paid: !credited && !declared && engine.has_pending_deposit(account),
            last_seq: engine.last_seq(),
        })
    }
}

impl ApiState {
    /// Admits `signed` in full, logs its refusal as a compact record, or rejects it with nothing logged. This applies
    /// in protocol version `V126` and later, and returns `None` while the log runs an earlier version. The API rejects
    /// these requests with nothing logged:
    /// - a request whose signature recovers to no key that the request's scope admits;
    /// - a request on a nonce that the signing key has used, which the log's nonces prove;
    /// - a request from a client over its door limits;
    /// - a request past the refusal allowance.
    ///
    /// The routes also reject these requests with nothing logged:
    /// - a body that the route cannot accept, which the route rejects before it recovers the signature;
    /// - a copy of a request that is still being screened.
    ///
    /// Error cases:
    /// - the signer is no key of the account the request's scope admits: `Unauthorized`
    /// - the nonce is one that the signing key has used: `InvalidNonce`
    /// - a never-credited account's client is over its share of the fresh-account budgets: `SetupLimited`
    /// - the compact record would pass the refusal allowance: `RateLimited`
    /// - the engine logs the record's refusal: the reason's answer (`refusal`)
    /// - the logged record produced no refusal: `Unavailable`
    /// - the sequencer has stopped
    pub(super) async fn admit_logged(
        &self,
        signed: Signed,
        before_credit: BeforeCredit,
        peer: Option<IpAddr>,
        seen: &mut Option<u64>,
    ) -> Result<Option<Admitted>, ApiError> {
        let Signed { account, signer, kind, digest, session, .. } = signed;
        let (nonce, expires_at, now) = (signed.auth.nonce, signed.auth.expires_at, self.clock.now_ms());
        let read = move |engine: &Engine| View::read(engine, account, signer, nonce, kind, now);
        let Some(view) = self.query(read).await? else { return Ok(None) };
        *seen = view.last_seq;
        let scoped = view.signer == SignerRole::Own || (view.signer == SignerRole::SessionKey && session);
        if !scoped {
            debug!(reason = ?Reject::InvalidSignature, "request refused");
            return Err(ApiError::Unauthorized("invalid signature"));
        }
        // A declaration from an account with a deposit pending has paid, so the paid declarations' buckets count it.
        let paid = view.paid && before_credit == BeforeCredit::Declaration;
        let outcome = match view.refusal {
            None => self.over_door(account, &view, paid, peer).await?,
            // The log's own nonces prove a nonce that the signing key has used, so its refusal needs no record. Anyone
            // can send a copy of a request that the log contains. A record of each copy would spend the allowance.
            Some(Reject::InvalidNonce { expected }) if nonce < expected => {
                debug!(nonce, expected, "request refused: a nonce the signing key has used");
                return Err(ApiError::InvalidNonce { expected });
            }
            Some(_) => Outcome::refused(view.refusal_wait_ms),
        };
        match outcome {
            Outcome::Full => Ok(Some(Admitted { auth: Some(signed.auth), standing: view.standing, logged: true })),
            Outcome::Past { wait_ms } => {
                debug!(wait_ms, "request refused: past the refusal allowance");
                if view.shared_wait_ms > 0 {
                    self.limits.refusal_allowance_full();
                }
                Err(ApiError::RateLimited(Duration::from_millis(wait_ms)))
            }
            Outcome::Record => {
                let record = RefusedRequest { account, signer, nonce, expires_at, kind, digest };
                Err(self.log_refusal(record).await)
            }
        }
    }

    /// Checks a request against the API's own buckets, and a declaration that has `paid` against those of paid
    /// declarations. A client over its share of the fresh-account budgets is rejected here.
    ///
    /// A request over its account's bucket is logged as a compact refusal. So is a request over a budget that its
    /// account, or every never-credited account, spends from. The engine finds the record's reason from its own
    /// buckets at its timestamp. A request within the buckets is logged in full, and the engine never rejects it for
    /// an empty bucket.
    ///
    /// Error cases:
    /// - a never-credited account's client is over its share: `SetupLimited`
    /// - the sequencer has stopped
    async fn over_door(
        &self,
        account: AccountId,
        view: &View,
        paid: bool,
        peer: Option<IpAddr>,
    ) -> Result<Outcome, ApiError> {
        let bucket = if view.credited {
            let limit = self.request_limit(account).await?;
            match view.signer {
                SignerRole::SessionKey => self.limits.check_session_account_at(account, limit),
                _ => self.limits.check_account_at(account, limit),
            }
        } else if paid {
            self.limits.check_paid_client(peer)?;
            self.limits.check_paid_account_shared(account)
        } else {
            self.limits.check_initial_client(peer)?;
            self.limits.check_initial_shared()
        };
        let Err(over) = bucket else { return Ok(Outcome::Full) };
        debug!(?over, "request over the API's bucket: logged as a compact refusal");
        Ok(Outcome::refused(view.refusal_wait_ms))
    }

    /// Logs `record` and answers with the reason that the engine logged for it. The sequencer logs nothing for a record
    /// past the refusal allowance, since records sent at the same time may have spent the allowance. Its answer then
    /// states the wait, and whether the allowance that accounts share turned the record away. When it did, this raises
    /// `api_refusal_allowance_full`.
    /// Error cases:
    /// - as `answer`
    /// - the sequencer has stopped, or sequencing is halted: `Unavailable`
    async fn log_refusal(&self, record: RefusedRequest) -> ApiError {
        let (reply, refused) = oneshot::channel();
        if self.tx.send(sequencer::Request::Refuse { record, reply }).await.is_err() {
            return ApiError::Unavailable;
        }
        let Ok(refused) = refused.await else { return ApiError::Unavailable };
        let (error, shared) = answer(refused);
        if shared {
            self.limits.refusal_allowance_full();
        }
        error
    }
}

/// Returns the answer to a compact refusal from the sequencer's `refused`. The result also says whether the allowance
/// that accounts share turned the record away.
/// Error cases:
/// - the record is past the refusal allowance when it is sequenced: `RateLimited`, with the wait at its timestamp
/// - the engine logs the record's refusal: the reason's answer (`refusal`)
/// - the logged record produced no refusal: `Unavailable`. The horizon guard, which bounds the micro-steps that a
///   replay dispute covers, can reject a command that way (`sequencer::alerts::horizon`).
fn answer(refused: Refused) -> (ApiError, bool) {
    match refused {
        Refused::Logged(events) => {
            let reason = events.iter().find_map(|event| match event {
                Event::RequestRefused { reason, .. } => Some(reason.as_ref()),
                _ => None,
            });
            let error = reason.map_or_else(
                || {
                    debug!(?events, "a compact refusal logged no refusal");
                    ApiError::Unavailable
                },
                refusal,
            );
            (error, false)
        }
        Refused::Past { wait_ms, shared } => {
            debug!(wait_ms, shared, "a compact refusal past the refusal allowance; nothing logged");
            (ApiError::RateLimited(Duration::from_millis(wait_ms)), shared)
        }
    }
}

/// Returns the answer to a request that the engine rejected as a compact record for `reason`. With no reason, the
/// engine found none at its timestamp, for example after a bucket refilled. The client may then send the request again.
pub(in crate::api) fn refusal(reason: Option<&Reject>) -> ApiError {
    debug!(?reason, "request refused in the log");
    match reason {
        Some(Reject::InvalidNonce { expected }) => ApiError::InvalidNonce { expected: *expected },
        Some(Reject::NotCredited) => ApiError::Forbidden("account has never been credited"),
        Some(Reject::NotDeclared) => ApiError::Forbidden("a never-credited account must declare first"),
        Some(Reject::RateLimited { tier, per_second }) => {
            let wait = Duration::from_millis(1_000u64.div_ceil(u64::from((*per_second).max(1))));
            match tier {
                Some(tier) => ApiError::TierLimited { wait, tier: *tier, per_second: *per_second },
                None => ApiError::RateLimited(wait),
            }
        }
        Some(Reject::SetupBudget) => ApiError::SetupLimited(Duration::from_secs(1)),
        _ => ApiError::Conflict(crate::api::NO_REASON),
    }
}

#[cfg(test)]
mod tests;
