//! Knock-outs, from `V103`.
//!
//! A market's listing may name it a knock-out of an underlying market, bull or bear (`KnockOutSpec`). The
//! knock-out market is priced by the same index as its underlying, offers guaranteed stops at the underlying's
//! values, and holds a trader's position as a long (bull) or short (bear) position in the underlying's direction,
//! with the trader's own level as that position's guaranteed stop.
//!
//! - **Direction.** An order in a knock-out market is the trader's: a buy opens or adds, a sell only reduces. The
//!   engine trades the underlying's direction, so a bear market's buy is a sell and its position a short
//!   (`order`). Everything after that boundary, pricing, financing, house exposure, splits and the log, is the
//!   underlying's. The order is turned right after its signature and its access screening pass, and the order
//!   checks that follow read the turned order.
//! - **Quotes.** A price command that stores the underlying's quotes also stores them for each of its knock-out
//!   markets, in the same command (`margin`). The family's marks therefore move together, before any trigger or
//!   close-out acts on them. A price command for a knock-out market itself is rejected.
//! - **Level.** A buy names the position's guaranteed stop, within the guaranteed-stop minimum distance and at most
//!   the distance at which the margin equals the notional; an add names the level held, and no request moves it.
//!   Only the take profit can be set on the position afterwards (`order`, `levels`).
//! - **Premium.** The market's guaranteed-stop rate on the notional at the level is paid, as a guaranteed stop's is,
//!   only when the level fires. It is held back from free margin while the position is open and never leaves the
//!   account's cash, so a position closed before its level costs nothing, whatever part of it is closed, and an exit
//!   pays the account whole.
//! - **Margin.** What the position can lose, its units times the distance from its entry to its level, joins the
//!   account's initial requirement with that premium (`margin`); its ordinary bands are one basis point, so only an
//!   account all but wiped is closed out.
//! - **Listing.** A knock-out market is held to its underlying's schedule, price rules, quote currency and
//!   financing, and offers guaranteed stops at its underlying's values (`listing`).

mod listing;
mod margin;
mod order;

pub use margin::{KnockOutPreview, KnockOutStanding};
use serde::{Deserialize, Serialize};

use crate::types::{MarketId, Side};

/// Which way a knock-out market's positions go in the underlying.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum KnockOutDirection {
    /// Long the underlying: the level lies below the index.
    Bull,
    /// Short the underlying: the level lies above the index.
    Bear,
}

impl KnockOutDirection {
    /// The side the engine trades the underlying on for a trader's `side` in this direction's market.
    pub fn underlying_side(self, side: Side) -> Side {
        match (self, side) {
            (KnockOutDirection::Bull, side) => side,
            (KnockOutDirection::Bear, Side::Buy) => Side::Sell,
            (KnockOutDirection::Bear, Side::Sell) => Side::Buy,
        }
    }
}

/// What a knock-out market is: a bull or bear market of `underlying`. Left out of a listing's encoding while unset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct KnockOutSpec {
    pub direction: KnockOutDirection,
    /// The listed market whose index prices this one.
    pub underlying: MarketId,
}
