//! The open-time leaves, from `V55`: kind 27 holds a position's open time (`holding_fee`), keyed by
//! its account (`address`) and market (`uint32`) as the position's own leaf is, with the value hash
//! `keccak256(abi.encode(int64 openedAt))`. The position leaf keeps `abi.encode(qty, entry)`, which
//! the vault's exit checks, so the open time sits beside it.

use std::collections::BTreeSet;

use alloy_primitives::B256;
use alloy_sol_types::SolValue;

use crate::engine::Engine;
use crate::merkle::keccak;
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId, Millis};

const OPEN_TIME: u8 = 27;

/// The key of the open time of `account`'s position in `market`.
pub fn open_time_key(account: AccountId, market: MarketId) -> B256 {
    keccak(&[&[OPEN_TIME], &account.0, &market.to_be_bytes()])
}

/// The value hash of an open-time leaf.
pub fn open_time_hash(opened_at: Millis) -> B256 {
    keccak(&[&opened_at.abi_encode()])
}

impl Engine {
    /// Whether `market` is a binary strike, listed or settled and removed, whose position leaves are bets: no open time
    /// or levels leaf is ever written there, as both belong to a CFD position, and its position leaf is the bet's. Only
    /// a strike leaves the market map, and a micro-step's witness gives every market a unit changes a position or bet in
    /// (`witness`), so it reads neither map of an account at a market of the other kind.
    pub(super) fn holds_bets(&self, market: MarketId) -> bool {
        let listed = (*self.markets).get(&market);
        self.in_binary_range(market) && listed.is_none_or(|held| self.lists_binary(market, held))
    }

    /// Whether `held`, listed as `market`, is a binary strike: only the engine lists one, and only in the range it
    /// lists them at, so a spec elsewhere is read for none, as a witness's spec would be decoded for it.
    pub(crate) fn lists_binary(&self, market: MarketId, held: &crate::engine::MarketState) -> bool {
        self.in_binary_range(market) && held.spec.is_binary() == Some(true)
    }

    /// From `V55`, the open-time leaves of `positions`, the positions changed since the last root, by
    /// key, `None` for one closed: whatever moves an open time records its position as changed.
    pub(super) fn open_time_leaves(&self, positions: &BTreeSet<(AccountId, MarketId)>) -> Vec<(B256, Option<B256>)> {
        if self.protocol_version < ProtocolVersion::V55 {
            return Vec::new();
        }
        positions
            .iter()
            .filter(|(_, market)| !self.holds_bets(*market))
            .map(|&(account, market)| {
                let opened_at = self.accounts.get(&account).and_then(|acct| acct.opened_at.get(&market));
                (open_time_key(account, market), opened_at.map(|at| open_time_hash(*at)))
            })
            .collect()
    }
}
