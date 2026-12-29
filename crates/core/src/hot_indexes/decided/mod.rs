//! This module checks that an index built from the accounts a micro-step's witness gives is complete for a market.
//!
//! Several indexes are built from the accounts given: a market's holders, a strike's holders, and the level and trail
//! indexes. A witness may give an account in part (`witness::entries`). An index is then complete for a market only
//! when every account given in part has its entries there decided, given or proven absent.
//!
//! A query of an index is a read in a step whose result depends on which accounts the index holds at one market. Each
//! query first calls `Engine::require_decided` for that market. The call ends the step with `Missing::IndexUndecided`
//! while an account given in part has an entry undecided there. A witness builder's trial records the market instead,
//! and the witness it then builds decides every account's entries there.
//!
//! Two kinds of read of these indexes make no such call. A walk of every account that holds a position reads every
//! market's holders, but needs only their union. It also visits each account whose positions the witness left out,
//! which the count in the account's leaf shows (`HotIndexes::positions_left_out`). A read of one account's own place in
//! an index follows a read of that account's entry at the market. That read ends the step if the witness left the
//! entry out.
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
    /// Ends the step if an account given in part may hold an entry at `market` that the witness left out. Each query of
    /// an index built from the accounts given calls this first for the query's market, as the module doc describes.
    /// The check covers every kind of entry, so it needs no market's listing to tell a strike from another market. A
    /// witness builder's trial records the market instead, and the witness it then builds decides every account's
    /// entries there.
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
