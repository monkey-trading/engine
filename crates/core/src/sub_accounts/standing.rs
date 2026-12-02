//! The owner's standing, from `V98`: a sub-account's volume tier, toxicity score and emissions are its owner's.
//!
//! - **Volume.** Each account keeps its own volume book, as its positions are its own, and the tier every account
//!   of an owner trades at is the one the books of all of them reach together, day by day (`volume_tier`). With
//!   it go the tier's benefits, margin floors, best-price bound, resting-order limit and request rate; resting
//!   orders and requests are still counted per account.
//! - **Toxicity.** Each account's markouts score its owner's toxicity score, whose add-on prices every account
//!   of the owner. A round trip is matched within one account's fills, as its positions are its own.
//! - **Emissions.** Each account's realised results and write-offs join its owner's open period result, so the
//!   owner's one emission ledger carries a sub-account's write-off as its own debt and the owner alone is
//!   entitled; the owner's weight is forfeited while any of its accounts holds negative cash at the cutoff.
//! - **Activation.** Each sub-account's toxicity score, open period result and emission ledger join its owner's.
//!   An entitlement a sub-account earned before stays its own, which a claim mints to its address.

use crate::emissions::{EmissionLedger, PeriodResult};
use crate::engine::Engine;
use crate::protocol::ProtocolVersion;
use crate::types::AccountId;

impl Engine {
    /// The account whose volume tier, toxicity score and emissions stand for `account`: from `V98` its owner if
    /// it is a sub-account (`standing_account`), and before it `account` itself.
    pub fn standing(&self, account: AccountId) -> AccountId {
        if self.protocol_version >= ProtocolVersion::V98 { self.standing_account(account) } else { account }
    }

    /// The accounts whose volume books set `account`'s tier: its standing account first, then from `V98` that
    /// account's sub-accounts, by index.
    pub(crate) fn standing_family(&self, account: AccountId) -> impl Iterator<Item = AccountId> + '_ {
        let owner = self.standing(account);
        let subs = (self.protocol_version >= ProtocolVersion::V98).then(|| self.linked_sub_accounts(owner));
        std::iter::once(owner).chain(subs.into_iter().flatten().map(|(_, sub)| sub))
    }

    /// Whether any account in `account`'s standing family holds negative cash.
    pub(crate) fn standing_negative_cash(&self, account: AccountId) -> bool {
        self.standing_family(account)
            .any(|member| self.accounts.get(&member).is_some_and(|acct| acct.balance.is_negative()))
    }

    /// When `version` activates `V98` over the log, joins each sub-account's toxicity score, open period result
    /// and emission ledger to its owner's, in the sub-accounts' order. Entitlements stay where they were earned.
    pub(crate) fn start_owner_standing(&mut self, version: ProtocolVersion) {
        if self.protocol_version >= ProtocolVersion::V98 || version < ProtocolVersion::V98 {
            return;
        }
        let links: Vec<(AccountId, AccountId)> =
            self.sub_accounts.iter().map(|(sub, link)| (*sub, link.owner)).collect();
        let now = self.now;
        for (sub, owner) in links {
            if let Some(score) = self.toxicity_scores.remove(&sub) {
                let joined = match self.toxicity_scores.get(&owner) {
                    Some(held) => held.joined(&score, now),
                    None => score.decayed_to(now),
                };
                self.toxicity_scores.insert(owner, joined);
            }
            if let Some(result) = self.period_results.remove(&sub) {
                let held = self.period_results.entry(owner).or_default();
                *held = joined_result(held, &result);
            }
            if let Some(ledger) = self.emission_ledgers.remove(&sub) {
                let held = self.emission_ledgers.entry(owner).or_default();
                *held = EmissionLedger { earned: held.earned + ledger.earned, debt: held.debt + ledger.debt };
            }
        }
    }
}

/// Two accounts' period results together: each sum added.
fn joined_result(a: &PeriodResult, b: &PeriodResult) -> PeriodResult {
    PeriodResult {
        realised: a.realised + b.realised,
        losses: a.losses + b.losses,
        written_off: a.written_off + b.written_off,
    }
}
