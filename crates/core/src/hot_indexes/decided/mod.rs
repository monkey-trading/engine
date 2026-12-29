//! This module checks that an index built from the accounts a micro-step's witness gives is complete for a market.
//!
//! Several indexes are built from the accounts given: a market's holders, a strike's holders, and the level and trail
//! indexes. A witness may give an account in part (`witness::entries`). Such an account has its positions, bets, open
//! times and levels given at the market of each of these entries of its own that the unit reads. It has them also at
//! each market where the unit queries one of these indexes. A query is a read that learns which accounts the index
//! holds at a market. An index is complete for a market only when every account given in part has its entries there
//! decided, given or proven absent. Each query therefore first calls `Engine::require_decided`, which ends the step
//! while any such entry is undecided. A read of one account's own place in an index is no query.
//!
//! A walk of every account that holds a position queries no one market, so it makes no such call. It also visits each
//! account whose positions the witness left out (`HotIndexes::positions_left_out`).
//!
//! The live engine gives every account whole, so the check finds no account to look at and costs nothing.

use crate::account::{Account, EntryKind};
use crate::engine::Engine;
use crate::tracked::{Missing, missing};
use crate::types::MarketId;

/// Returns whether a witness gave `acct` in part, so that its entries at a market may be undecided.
pub(super) fn in_part(acct: &Account) -> bool {
    let partial = |left: bool, trial: bool| left && !trial;
    partial(acct.positions.left().is_some(), acct.positions.probe().is_some())
        || partial(acct.binaries.left().is_some(), acct.binaries.probe().is_some())
        || partial(acct.opened_at.left().is_some(), acct.opened_at.probe().is_some())
        || partial(acct.levels.left().is_some(), acct.levels.probe().is_some())
}

impl Engine {
    /// Ends the step if an account given in part may hold an entry at `market` that the witness left out. A query of an
    /// index built from the accounts given, a read that learns which accounts the index holds at a market, calls this
    /// first for that market. The check covers every kind of
    /// entry, so it needs no market's listing to tell a strike from another market. A witness builder's trial records
    /// the market instead, and the witness it then builds decides every account's entries there.
    pub(crate) fn require_decided(&self, market: MarketId) {
        let Some(indexes) = self.hot_indexes.as_ref() else { return };
        if let Some(probe) = &indexes.probe {
            probe.record(None, EntryKind::Position, Some(u64::from(market)));
        }
        for account in &indexes.partial {
            let Some(acct) = (*self.accounts).get(account) else { continue };
            let decided = acct.positions.decided(&market)
                && acct.binaries.decided(&market)
                && acct.opened_at.decided(&market)
                && acct.levels.decided(&market);
            if !decided {
                missing(Missing::IndexUndecided(market));
            }
        }
    }
}

#[cfg(test)]
mod tests;
