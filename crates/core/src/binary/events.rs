//! What binaries emit.

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use super::ExpiryKind;
use crate::Fixed;
use crate::types::{AccountId, MarketId, Millis, Side};

/// A binary the engine listed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinaryListed {
    pub market: MarketId,
    pub underlying: MarketId,
    pub kind: ExpiryKind,
    pub strike: Fixed,
    pub expiry_ms: Millis,
}

/// A contract bought, sold back or opened short, at a yes price, for `cash`: negative paid in, positive paid out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinaryFilled {
    pub account: AccountId,
    pub market: MarketId,
    /// The side of the order: a buy takes yes up or no down, a sell the reverse.
    pub side: Side,
    pub qty: Fixed,
    /// The yes price the fill dealt at: the quote's ask for a buy, its bid for a sell.
    pub price: Fixed,
    /// The change to the account's cash.
    pub cash: Fixed,
    /// The contracts the account holds after it: positive yes, negative no.
    pub held: Fixed,
}

/// A binary settled or voided, once for the market, with its holders' payouts in aggregate: the per-holder rows are
/// the command's derived output (`Engine::take_derived`), in account order, under `payouts_root` (`payouts`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinarySettled {
    pub market: MarketId,
    pub strike: Fixed,
    pub expiry_ms: Millis,
    /// The average the index settled at, `None` for a window with no index.
    pub average: Option<Fixed>,
    /// Whether the yes side won; false for a void bet, which refunds both sides.
    pub yes: bool,
    pub void: bool,
    /// The accounts that held contracts, each paid one row.
    pub holders: u64,
    /// What the holders were paid in all.
    pub paid: Fixed,
    /// The root over the holders' payouts; zero when none held contracts.
    pub payouts_root: B256,
}
