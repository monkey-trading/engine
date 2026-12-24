//! What binaries emit.

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use super::ExpiryKind;
use crate::Fixed;
use crate::types::{AccountId, MarketId, Millis, Side};

/// A binary the engine listed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct BinaryListed {
    pub market: MarketId,
    pub underlying: MarketId,
    pub kind: ExpiryKind,
    pub strike: Fixed,
    pub expiry_ms: Millis,
}

/// A contract bought, sold back or opened short, at a yes price, for `cash`: negative paid in, positive paid out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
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

/// A binary settled or voided, with the payouts of the holders the command paid in aggregate: the per-holder rows are
/// the command's derived output (`Engine::take_derived`), in account order, under `payouts_root` (`payouts`). Before
/// `V109` a command pays every holder of the strike; from it, each command that settles the strike or pays some of its
/// holders logs one, `holders` 0 for a strike nobody held, naming the holders it leaves to the next.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct BinarySettled {
    pub market: MarketId,
    pub strike: Fixed,
    pub expiry_ms: Millis,
    /// The average the index settled at, `None` for a window with no index.
    pub average: Option<Fixed>,
    /// Whether the yes side won; false for a void bet, which refunds both sides.
    pub yes: bool,
    pub void: bool,
    /// The holders the command paid, each one row.
    pub holders: u64,
    /// What they were paid in all.
    pub paid: Fixed,
    /// The root over their payouts; zero when it paid none.
    pub payouts_root: B256,
    /// From `V109`, the holders left for later commands to pay; the strike is settled once none are. Left out of the
    /// encoding while zero, as it always is before `V109`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub remaining: u64,
}

fn is_zero(count: &u64) -> bool {
    *count == 0
}
