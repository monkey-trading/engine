//! Logs the refusals of signed client requests, and stores the request buckets and refusal allowances that the
//! refusals read. These rules apply in protocol version `V126` and later (`LOGGED_REFUSALS`). A replay therefore checks
//! each logged refusal. The node leaves a few refusals unlogged, which `docs/security-model.md` lists.
//!
//! A request whose refusal would change no state is logged as a compact record, `RefusedRequest`. The record contains
//! the account, the signer, the nonce, the expiry, the kind of request and the digest that the client signed. It
//! contains no signature and no body, so nobody can send the request again from the public log. The engine decides
//! the record's reason from its own state at the sequencer's timestamp (`request_verdict`). The reasons are these:
//! - the nonce is not the next nonce of its sequence;
//! - the account was never credited, and the request is not a declaration or a session-key request;
//! - a never-credited account sends a session-key request before it declares;
//! - the account's request bucket contains no token;
//! - the setup budget of never-credited accounts contains no token.
//!
//! The engine logs a record with no reason when it finds none. A request whose refusal changes state is logged in
//! full. An example is an expired request on its next nonce, which uses the nonce.
//!
//! A signed request on its next nonce spends a token of its account's bucket before the nonce is used, if the bucket
//! contains one. The account's own key spends one bucket, and all its session keys share another. A credited
//! account's bucket refills at its volume tier's request rate, or at `DEFAULT_REQUESTS_PER_SECOND` when the tier sets
//! no rate. The bucket contains `BURST_SECONDS` of that rate. A never-credited account's setup request spends a token
//! of a budget that all such accounts share. The engine never rejects a request logged in full for an empty bucket.
//!
//! The node counts requests in buckets of its own as they arrive. It logs a request over them as a compact record.
//! The engine rejects that record for an empty bucket only while its own bucket is also empty.
//!
//! A compact record spends a token of the refusal allowance (`refusal_wait_ms`). A credited account's record spends
//! its account's share and the global budget. A never-credited account's record spends the share that all such
//! accounts take together, and the global budget. The node logs no record past the allowance, and answers that
//! request as rate limited.

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use crate::auth::RequestAuth;
use crate::engine::Engine;
use crate::event::Events;
use crate::event::{Event, Reject};
use crate::merkle::tree::LeafUpdate;
use crate::merkle::{json_hash, request_budgets_key};
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, Millis};

mod bucket;
mod reissue;
pub use bucket::{Bucket, Rate};
pub use reissue::{LOGGED_REISSUES, ReissueRequest};

/// The first protocol version in which the engine logs refusals and stores request buckets.
pub const LOGGED_REFUSALS: ProtocolVersion = ProtocolVersion::V126;

/// The request rate of a credited account whose volume tier sets no rate, in signed requests a second. The value is
/// ten, the production template's `api.per_account` rate, so the engine's buckets agree with the API's.
pub const DEFAULT_REQUESTS_PER_SECOND: u64 = 10;
/// The seconds of its rate that each of a credited account's request buckets contains. The value is two, the
/// production template's `api.request_bursts`, so the engine's buckets agree with the API's.
pub const BURST_SECONDS: u64 = 2;
/// A credited account's share of the refusal allowance. The share is one record a second, with a burst of twenty. One
/// account can then spend at most a thirtieth of the global burst, so it cannot stop the records of other accounts.
pub const REFUSALS_PER_ACCOUNT: Rate = Rate { per_minute: 60, burst: 20 };
/// The refusal allowance that every account shares. The allowance is ten records a second, with a burst of 600. It
/// limits the log's growth from compact records to about 0.72 GB a day.
pub const REFUSALS: Rate = Rate::per_second(10, 60);
/// The part of the refusal allowance that never-credited accounts share. The part is one record a second, with a
/// burst of sixty. Such accounts cost nothing to create, so their records spend at most a tenth of the global rate.
pub const UNCREDITED_REFUSALS: Rate = Rate { per_minute: 60, burst: 60 };
/// The setup budget that never-credited accounts share for their declarations and session-key requests. The budget is
/// sixty requests a minute, with a burst of 120. It equals the production template's `api.fresh_accounts.shared`, so
/// the engine's budget agrees with the API's.
pub const SETUP: Rate = Rate { per_minute: 60, burst: 120 };

/// A kind of signed client request. The kind decides whether a never-credited account may send the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RequestKind {
    Order,
    Oco,
    MultiOrder,
    Cancel,
    CancelAll,
    CloseAll,
    Levels,
    Withdrawal,
    Declaration,
    RegisterSessionKey,
    RevokeSessionKey,
    OpenSubAccount,
    Transfer,
    SubscribeNotes,
    RedeemNotes,
}

impl RequestKind {
    /// Returns whether a never-credited account may send the request. Such an account may send a declaration, and
    /// session-key requests once it has declared.
    pub fn is_setup(self) -> bool {
        matches!(self, RequestKind::Declaration | RequestKind::RegisterSessionKey | RequestKind::RevokeSessionKey)
    }
}

/// The compact record of a signed request that the engine rejects with no change of state. `digest` is the EIP-712
/// hash that the request's signature covers, under the domain of the sequencer's chain and vault.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RefusedRequest {
    pub account: AccountId,
    pub signer: AccountId,
    pub nonce: u64,
    pub expires_at: Millis,
    pub kind: RequestKind,
    pub digest: B256,
}

/// A credited account's request buckets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RequestBuckets {
    /// Counts the requests that its own key signs, and its owner's key for a sub-account.
    #[serde(default, skip_serializing_if = "Bucket::is_default")]
    pub own: Bucket,
    /// Counts the requests that all its session keys sign together.
    #[serde(default, skip_serializing_if = "Bucket::is_default")]
    pub session: Bucket,
    /// Counts its share of the refusal allowance.
    #[serde(default, skip_serializing_if = "Bucket::is_default")]
    pub refusals: Bucket,
}

/// The budgets every account shares.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RequestBudgets {
    /// The global refusal allowance (`REFUSALS`).
    #[serde(default, skip_serializing_if = "Bucket::is_default")]
    pub refusals: Bucket,
    /// The refusal allowance never-credited accounts share (`UNCREDITED_REFUSALS`).
    #[serde(default, skip_serializing_if = "Bucket::is_default")]
    pub uncredited_refusals: Bucket,
    /// The setup budget never-credited accounts share (`SETUP`).
    #[serde(default, skip_serializing_if = "Bucket::is_default")]
    pub setup: Bucket,
}

impl Engine {
    /// Returns whether the rules of `LOGGED_REFUSALS` apply.
    fn logs_refusals(&self) -> bool {
        self.protocol_version >= LOGGED_REFUSALS
    }

    /// Returns the nonce sequence of a request for `account` signed by `signer`. The sequence is the account's own when
    /// the account's key signs, or for a sub-account its owner's key. Otherwise it is the session key's own.
    fn request_sequence(&self, account: AccountId, signer: AccountId) -> AccountId {
        let owner = self.sub_accounts.get(&account).map(|sub| sub.owner);
        if signer == account || owner == Some(signer) { account } else { signer }
    }

    /// Returns whether `account` stands on a credited account. That is its own account, or its owner's for a
    /// sub-account.
    fn stands_credited(&self, account: AccountId) -> bool {
        self.accounts.contains_key(&self.standing_account(account))
    }

    /// Returns the request rate of `account`'s buckets. The result has three parts. The first is the tier that sets the
    /// rate, or `None` when no tier sets it. The others are the requests a second, and the rate with its burst.
    pub fn request_rate(&self, account: AccountId) -> (Option<usize>, u64, Rate) {
        let limit = self.request_limit(account);
        let per_second = limit.map_or(DEFAULT_REQUESTS_PER_SECOND, |limit| u64::from(limit.per_second));
        (limit.map(|limit| limit.tier), per_second, Rate::per_second(per_second, BURST_SECONDS))
    }

    /// Returns the reason that the engine finds at `now` to reject a compact record of a request for `account`, signed
    /// by `signer` with `nonce`. The reason is the one `standing_refusal` gives, or else an empty bucket. The result is
    /// `None` when the engine finds no reason.
    pub fn request_verdict(
        &self,
        account: AccountId,
        signer: AccountId,
        nonce: u64,
        kind: RequestKind,
        now: Millis,
    ) -> Option<Reject> {
        if let Some(reason) = self.standing_refusal(account, signer, nonce, kind) {
            return Some(reason);
        }
        if !self.stands_credited(account) {
            let setup = self.request_budgets.unwrap_or_default().setup;
            return (!setup.holds(now, SETUP)).then_some(Reject::SetupBudget);
        }
        let own = self.request_sequence(account, signer) == account;
        self.bucket_refusal(account, own, now)
    }

    /// Returns `Reject::RateLimited` when the bucket of credited `account` contains no token at `now`. The bucket is
    /// the account's own when `own` is true, and its session keys' otherwise. The result is `None` when the bucket
    /// contains a token.
    fn bucket_refusal(&self, account: AccountId, own: bool, now: Millis) -> Option<Reject> {
        let buckets = self.request_buckets.get(&account).copied().unwrap_or_default();
        let bucket = if own { buckets.own } else { buckets.session };
        let (tier, per_second, rate) = self.request_rate(account);
        let per_second = u32::try_from(per_second).unwrap_or(u32::MAX);
        (!bucket.holds(now, rate)).then_some(Reject::RateLimited { tier, per_second })
    }

    /// Returns the reason that the engine's nonces, credits and declarations give to reject a compact record of a
    /// request for `account`, signed by `signer` with `nonce`. The buckets play no part. The reasons are these:
    /// - a nonce other than the next nonce of the request's sequence;
    /// - an account never credited, for a request that is not a setup request;
    /// - a session-key request before a declaration.
    pub fn standing_refusal(
        &self,
        account: AccountId,
        signer: AccountId,
        nonce: u64,
        kind: RequestKind,
    ) -> Option<Reject> {
        let expected = self.next_request_nonce(self.request_sequence(account, signer));
        if nonce != expected {
            return Some(Reject::InvalidNonce { expected });
        }
        if self.stands_credited(account) {
            return None;
        }
        if !kind.is_setup() {
            return Some(Reject::NotCredited);
        }
        let declares = kind == RequestKind::Declaration;
        (!declares && !self.declared(self.standing_account(account))).then_some(Reject::NotDeclared)
    }

    /// Returns the milliseconds from `now` until a compact record of a request for `account` fits the refusal
    /// allowance. The allowance is the account's share, or the share that never-credited accounts take together, and
    /// the global budget. The result is zero when the record fits now.
    pub fn refusal_wait_ms(&self, account: AccountId, now: Millis) -> u64 {
        let own = if self.stands_credited(account) {
            let buckets = self.request_buckets.get(&account).copied().unwrap_or_default();
            buckets.refusals.wait_ms(now, REFUSALS_PER_ACCOUNT)
        } else {
            0
        };
        own.max(self.shared_refusal_wait_ms(account, now))
    }

    /// Returns the milliseconds from `now` until a compact record of a request for `account` fits the refusal
    /// allowance that accounts share. That is the global budget, and for a never-credited account the share that
    /// such accounts take together. The result is zero when the record fits them now.
    pub fn shared_refusal_wait_ms(&self, account: AccountId, now: Millis) -> u64 {
        let budgets = self.request_budgets.unwrap_or_default();
        let uncredited = if self.stands_credited(account) {
            0
        } else {
            budgets.uncredited_refusals.wait_ms(now, UNCREDITED_REFUSALS)
        };
        uncredited.max(budgets.refusals.wait_ms(now, REFUSALS))
    }

    /// Spends a token of the bucket that a signed request for `account` on its next nonce counts in, if the bucket
    /// contains one. The caller uses the nonce afterwards. This applies in protocol version `V126` and later.
    ///
    /// A credited account spends its own bucket. It spends the bucket of its session keys when `sequence`, the
    /// request's nonce sequence, is a session key's. A never-credited account spends the setup budget that such
    /// accounts share. A request on another nonce spends nothing, since its refusal changes nothing. The engine never
    /// rejects a request logged in full for an empty bucket. Only a compact record gives that reason.
    pub(crate) fn spend_request(&mut self, account: AccountId, sequence: AccountId, auth: &RequestAuth) {
        if !self.logs_refusals() || auth.nonce != self.next_request_nonce(sequence) {
            return;
        }
        let now = self.now;
        if !self.stands_credited(account) {
            self.request_budgets.get_or_insert_with(RequestBudgets::default).setup.spend(now, SETUP);
            return;
        }
        self.spend_bucket(account, sequence == account);
    }

    /// Spends a token of a bucket of credited `account`, if the bucket contains one. The bucket is the account's own
    /// when `own` is true, and its session keys' otherwise.
    fn spend_bucket(&mut self, account: AccountId, own: bool) {
        let (_, _, rate) = self.request_rate(account);
        let mut buckets = self.request_buckets.get(&account).copied().unwrap_or_default();
        let bucket = if own { &mut buckets.own } else { &mut buckets.session };
        if bucket.take(self.now, rate) {
            self.request_buckets.insert(account, buckets);
        }
    }

    /// Applies a compact record. The engine logs the reason that it finds for the record, or no reason, and spends a
    /// token of the refusal allowance.
    pub(crate) fn refuse_request(&mut self, request: &RefusedRequest, events: &mut Events) {
        let RefusedRequest { account, signer, nonce, kind, .. } = *request;
        let reason =
            if self.logs_refusals() { self.request_verdict(account, signer, nonce, kind, self.now) } else { None };
        if self.logs_refusals() {
            self.spend_refusal(account);
        }
        events.push(Event::RequestRefused { account, signer, nonce, reason });
    }

    /// Returns the write of the leaf of the budgets that every account shares. Every root writes this leaf once a
    /// budget is spent, in the same way that every root writes the remaining state's leaf.
    pub(crate) fn request_budgets_update(&self) -> Option<LeafUpdate> {
        let budgets = self.request_budgets.as_ref()?;
        Some(LeafUpdate::hashed(request_budgets_key(), Some(json_hash(budgets))))
    }

    /// Spends a token of the refusal allowance for a compact record of a request for `account`, if a token is left.
    fn spend_refusal(&mut self, account: AccountId) {
        let now = self.now;
        if self.stands_credited(account) {
            let mut buckets = self.request_buckets.get(&account).copied().unwrap_or_default();
            buckets.refusals.spend(now, REFUSALS_PER_ACCOUNT);
            self.request_buckets.insert(account, buckets);
        } else {
            let budgets = self.request_budgets.get_or_insert_with(RequestBudgets::default);
            budgets.uncredited_refusals.spend(now, UNCREDITED_REFUSALS);
        }
        let budgets = self.request_budgets.get_or_insert_with(RequestBudgets::default);
        budgets.refusals.spend(now, REFUSALS);
    }
}
