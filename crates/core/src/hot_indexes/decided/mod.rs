//! This module checks that an index built from the accounts a micro-step's witness gives is complete for a market.
//!
//! Several indexes are built from the accounts given: a market's holders, a strike's holders, and the level and trail
//! indexes. A witness may give an account in part (`witness::entries`). An index is then complete for a market only
//! when every account given in part has its entries there decided. An entry is decided when the witness gives it or
//! proves it absent.
//!
//! A query of an index is a read whose result depends on which accounts the index holds at one market. Only a read that
//! `Witness::step` can make is a query, and the two reads below are not queries either. `Witness::step` never makes
//! three kinds of read:
//!
//! - a read made only in the live path. The live path runs every unit of a command in one call, and no witness's step
//!   runs it.
//! - a read made only in protocol versions up to `V115`, since `Witness::step` rejects a unit under those versions.
//! - a read that a witness's step skips, such as the horizon bound. `open_guard` and `keep_boundary` skip it when the
//!   step is given a root, as every witness's step is (`machine::horizon`).
//!
//! Each query first calls `Engine::require_decided` for its market. The call ends the step with
//! `Missing::IndexUndecided` while an account given in part has an entry undecided there. A witness builder's trial
//! records the market instead, and the witness it then builds decides every account's entries there.
//!
//! The two reads that are not queries make no such call. The first is the walk of every account that holds a position
//! (`Engine::next_holder`). The walk visits each such account in account order. It reads every market's holders, and
//! also visits each account that has positions the witness left out (`HotIndexes::positions_left_out`). The account's
//! leaf counts its positions, so the step knows which accounts those are. Every market's holders and the accounts in
//! `positions_left_out` together are every account given that has a position. A read of only some markets' holders has
//! no such guarantee, so it is a query.
//!
//! The second is a read of one account's own place in an index at a market. It follows a read of that account's entry
//! at the same market. The read of the entry ends the step if the witness left the entry out.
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
