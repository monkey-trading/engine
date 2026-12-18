//! The binary holdings' leaves, from `V107` (`binary`):
//! - each holding is a position leaf at its binary market, which its account's leaf counts in `openPositions`: a yes
//!   holding as its contracts at entry 0, a no holding as its contracts held short at entry 1, so that the vault's exit,
//!   which pays an account its balance plus each position's `(mark - entry) * qty`, pays a yes contract the market's
//!   mark (the yes mid) and a no contract one less it;
//! - beside it, a leaf of kind 43 keyed by the account and the market hashes the holding's JSON, the contracts and
//!   the yes price they were opened at, which the position leaf does not hold;
//! - the market's leaf holds the clients' contracts as `client_qty` (yes less no) and `client_cost` (no, negated), the
//!   same convention, so the exit values the house's side at the same mark.

use std::collections::BTreeSet;

use alloy_primitives::B256;

use crate::Fixed;
use crate::account::Position;
use crate::binary::BINARY_ID_BASE;
use crate::engine::Engine;
use crate::merkle::tree::LeafUpdate;
use crate::merkle::{json_hash, keccak};
use crate::notes::NOTES_MARKET;
use crate::types::{AccountId, MarketId};

const BINARY_HOLDING: u8 = 43;

/// The key of `account`'s holding leaf in `market`.
pub fn binary_holding_key(account: AccountId, market: MarketId) -> B256 {
    keccak(&[&[BINARY_HOLDING], &account.0, &market.to_be_bytes()])
}

/// The position the exit sees for a holding of `qty` contracts: yes at entry 0, no at entry 1.
pub(crate) fn exit_position(holding: &Position) -> Position {
    let entry = if holding.qty.is_negative() { Fixed::from_int(1) } else { Fixed::ZERO };
    Position { qty: holding.qty, entry }
}

impl Engine {
    /// The holding of `account` in `market`, if it has one.
    pub(crate) fn binary_holding(&self, account: AccountId, market: MarketId) -> Option<Position> {
        self.accounts.get(&account)?.binaries.get(&market).copied()
    }

    /// The writes of the holding leaves of `positions`, those changed since the last root.
    pub(super) fn binary_leaves(&self, positions: &BTreeSet<(AccountId, MarketId)>) -> Vec<LeafUpdate> {
        positions
            .iter()
            .filter(|&&(_, market)| (BINARY_ID_BASE..NOTES_MARKET).contains(&market))
            .map(|&(account, market)| {
                let held = self.accounts.get(&account).and_then(|acct| acct.binaries.held().get(&market).copied());
                let holding = held.map(|holding| json_hash(&holding));
                LeafUpdate::hashed(binary_holding_key(account, market), holding)
            })
            .collect()
    }
}
