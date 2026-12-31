//! The levels leaves, from `V79`: kind 29 holds a position's take profit and stop loss (`levels`), keyed
//! by its account (`address`) and market (`uint32`) as the position's own leaf is, with the value hash
//! `keccak256(abi.encode(bool hasTakeProfit, int128 takeProfit, bool hasStopLoss, int128 stopLoss))`,
//! an absent level encoding as `false, 0`; from `V96` a position holding a trail appends `(int64 bps, uint64 since,
//! bool long)`, and one without keeps the four-word encoding; from `V97` a guaranteed stop loss's leaf appends
//! `bool true`, which an ordinary one's leaves out; from `V102` one that carries a premium rate (`int64 tenthBps`)
//! appends it after that; from `V112` levels set under it append their sequence (`uint64 orderId`) last. A position
//! without levels has no such leaf, and an account
//! proof proves that absence for it (`NoLevelsProof`, checked with `verify_absent`).

use std::collections::BTreeSet;

use alloy_primitives::B256;
use alloy_sol_types::SolValue;

use crate::engine::Engine;
use crate::levels::PositionLevels;
use crate::merkle::keccak;
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId};

const LEVELS: u8 = 29;

/// The key of the levels of `account`'s position in `market`.
pub fn levels_key(account: AccountId, market: MarketId) -> B256 {
    keccak(&[&[LEVELS], &account.0, &market.to_be_bytes()])
}

/// The value hash of a levels leaf.
pub fn levels_hash(levels: &PositionLevels) -> B256 {
    // Every field is named, so a field added to `PositionLevels` fails to compile until the leaf holds it.
    let PositionLevels { take_profit, stop_loss, trail, guaranteed, premium_tenth_bps, sequence } = levels;
    let encoded = (
        take_profit.is_some(),
        take_profit.unwrap_or_default().raw(),
        stop_loss.is_some(),
        stop_loss.unwrap_or_default().raw(),
    );
    let body = match trail {
        None if *guaranteed && premium_tenth_bps.is_some() => {
            let rate = premium_tenth_bps.unwrap_or_default();
            (encoded.0, encoded.1, encoded.2, encoded.3, true, rate).abi_encode()
        }
        None if *guaranteed => (encoded.0, encoded.1, encoded.2, encoded.3, true).abi_encode(),
        None => encoded.abi_encode(),
        Some(trail) => {
            let (a, b, c, d) = encoded;
            (a, b, c, d, trail.bps, trail.since, trail.long).abi_encode()
        }
    };
    match sequence {
        None => keccak(&[&body]),
        Some(sequence) => keccak(&[&body, &sequence.abi_encode()]),
    }
}

/// Whether `levels_hash` binds every field `levels` holds, and no other levels hash the same: a trailing stop is never
/// guaranteed and carries no premium rate, only a guaranteed stop carries one, and the levels carry their sequence, so
/// that each form hashes a body of its own length. The engine keeps them so from `V116`, whose activation gives levels
/// set before `V112` sequence 0. A micro-step's witness refuses any other levels (`witness`).
pub(crate) fn levels_bound(levels: &PositionLevels) -> bool {
    let unrated = levels.premium_tenth_bps.is_none();
    let formed = match levels.trail {
        Some(_) => !levels.guaranteed && unrated,
        None => levels.guaranteed || unrated,
    };
    formed && levels.sequence.is_some()
}

impl Engine {
    /// From `V79`, the levels leaves of `positions`, the positions changed since the last root, by key,
    /// with each position's levels, `None` for one without: whatever changes levels records their
    /// position as changed.
    #[allow(clippy::type_complexity)]
    pub(super) fn levels_leaves(
        &self,
        positions: &BTreeSet<(AccountId, MarketId)>,
    ) -> Vec<((AccountId, MarketId), Option<PositionLevels>)> {
        if self.protocol_version < ProtocolVersion::V79 {
            return Vec::new();
        }
        positions
            .iter()
            .filter(|(_, market)| !self.holds_bets(*market))
            .map(|&(account, market)| {
                let levels = self.accounts.get(&account).and_then(|acct| acct.levels.get(&market)).copied();
                ((account, market), levels)
            })
            .collect()
    }
}
