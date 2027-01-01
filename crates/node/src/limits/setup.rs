//! Checks the fresh-account budgets, which a never-credited account's declarations and session-key requests spend.
//! In protocol versions up to `V125`, the API rejects a request over any of them. In protocol version `V126` and
//! later, the API still rejects a client over its share at the door. A request over a budget that its account or
//! every never-credited account spends from is logged as a compact refusal. The engine finds its reason from its own
//! setup budget (`engine_core::request_limits`).

use std::net::IpAddr;

use engine_core::types::AccountId;
use governor::clock::Clock;

use super::{ApiLimits, check, client_key};
use crate::api::ApiError;

impl<C: Clock + Clone> ApiLimits<C> {
    /// Counts one declaration or session-key request from a never-credited account: first against
    /// its client's share, so no one client can take the whole budget, then against the budget all
    /// clients share, so fresh signing keys cannot multiply it. These are the requests a wallet can
    /// put in the public log for free, so an exhausted shared budget raises `api_initial_budget_full`:
    /// every new wallet is rejected while it lasts.
    /// Error cases:
    /// - the client is over its share, or the shared budget is exhausted: `SetupLimited`
    pub(crate) fn check_initial_account(&self, ip: Option<IpAddr>) -> Result<(), ApiError> {
        self.check_initial_client(ip)?;
        self.check_initial_shared()
    }

    /// Counts one request against the client's share of `check_initial_account`.
    /// Error cases:
    /// - the client is over its share: `SetupLimited`
    pub(crate) fn check_initial_client(&self, ip: Option<IpAddr>) -> Result<(), ApiError> {
        match ip {
            Some(ip) => setup_limited(check(&self.initial_per_ip, &client_key(ip), "initial_ip")),
            None => Ok(()),
        }
    }

    /// Counts one request against the budget that all clients share in `check_initial_account`.
    /// Error cases:
    /// - the shared budget is exhausted: `SetupLimited`
    pub(crate) fn check_initial_shared(&self) -> Result<(), ApiError> {
        setup_limited(check(&self.initial_accounts, &(), "initial_account"))
            .inspect_err(|_| self.initial_accounts_full.raise(&"fresh-account admissions"))
    }

    /// Counts one declaration from a never-credited account with a pending deposit, which has paid:
    /// it takes nothing from the unpaid budgets. The account is held to the client share's rate, so a
    /// declaration the engine keeps rejecting cannot be repeated freely, its client `ip` to the same
    /// rate for all its paid wallets, and all paid declarations to a budget of their own at the shared
    /// rate, so no one client and no crowd of paid wallets takes it all. A refusal spends the tokens of
    /// the buckets checked before the one that rejected it. An exhausted paid budget raises
    /// `api_paid_declaration_budget_full`.
    /// Error cases:
    /// - the account or its client is over its rate, or the paid budget is exhausted: `SetupLimited`
    pub(crate) fn check_paid_declaration(&self, account: AccountId, ip: Option<IpAddr>) -> Result<(), ApiError> {
        setup_limited(check(&self.paid_declarations, &account, "paid_declaration"))?;
        self.check_paid_client(ip)?;
        self.check_paid_shared()
    }

    /// Counts one declaration against the client's rate in `check_paid_declaration`.
    /// Error cases:
    /// - the client is over its rate: `SetupLimited`
    pub(crate) fn check_paid_client(&self, ip: Option<IpAddr>) -> Result<(), ApiError> {
        match ip {
            Some(ip) => setup_limited(check(&self.paid_per_ip, &client_key(ip), "paid_declaration_ip")),
            None => Ok(()),
        }
    }

    /// Counts one declaration against the account's rate, and against the budget that all paid declarations share, in
    /// `check_paid_declaration`.
    /// Error cases:
    /// - the account is over its rate, or the paid budget is exhausted: `SetupLimited`
    pub(crate) fn check_paid_account_shared(&self, account: AccountId) -> Result<(), ApiError> {
        setup_limited(check(&self.paid_declarations, &account, "paid_declaration"))?;
        self.check_paid_shared()
    }

    /// Counts one declaration against the budget that all paid declarations share.
    /// Error cases:
    /// - the paid budget is exhausted: `SetupLimited`
    fn check_paid_shared(&self) -> Result<(), ApiError> {
        setup_limited(check(&self.paid_declarations_shared, &(), "paid_declaration_shared"))
            .inspect_err(|_| self.paid_declarations_full.raise(&"paid declarations"))
    }
}

/// Answers a fresh-account refusal as `SetupLimited`, so the client is told to try again later
/// rather than that it sent too many requests.
fn setup_limited(checked: Result<(), ApiError>) -> Result<(), ApiError> {
    checked.map_err(|e| match e {
        ApiError::RateLimited(wait) => ApiError::SetupLimited(wait),
        other => other,
    })
}
