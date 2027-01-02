//! Take-profit and stop-loss levels on a position, from `V79`.
//!
//! - **Set.** An order may name a take profit and a stop loss, each optional, which the position its
//!   fill leaves on the order's side takes, each in place of its own, keeping a level the order does
//!   not name; a resting entry order holds them until it fills. A signed request sets, moves or removes
//!   a position's levels, taking exactly those it names. A reduce-only order naming levels is refused,
//!   as it opens nothing for them to protect.
//! - **Distance.** A level lies at least its market's minimum distance (`MarketSpec`) beyond its
//!   reference price, on its own side, or is refused as `level_too_close`: the closing price of the
//!   whole position now (at the live index, or at the last mark while the market is shut), the
//!   closing price of the position a market order leaves at its fill's index, or a resting entry
//!   order's own price. Only a new or moved level, or a stop loss that becomes guaranteed, is checked, and only when it is set.
//! - **Trigger.** A level fires when the closing price of the whole position, as a reduce-only close
//!   of it would fill now, reaches it: a long's stop loss at or below it and take profit at or above
//!   it, mirrored for a short. Levels are checked on each price in their market, after its resting
//!   orders and before its close-outs, and when an entry's fill attaches them, never while the market
//!   cannot trade. The stop loss fills at that closing price, gap included; the take profit at its
//!   level or better. A derived index finds the levels a price reaches (`hot_indexes::levels`).
//! - **Lifecycle.** Levels follow the whole position: an add or a partial close keeps them, and every
//!   full close, a reversal and a split that rounds the position to zero removes them, each with an
//!   event saying why.
//! - **Trailing stop.** From `V96` the stop loss may be a trail in bps (`trail`, `peaks`): it follows the
//!   index's best since it attached and fires as a stop loss does. A position holds a stop loss or a
//!   trail, never both.
//! - **Slots.** A market's levels use one slot of the account's resting-order limit; a first level
//!   on a position needs a free one, and a falling tier never removes levels already set.

mod bounds;
mod closing;
mod index;
mod keys;
mod peaks;
mod request;
mod trail;
mod trigger;
pub(crate) use trigger::{LevelFire, LevelRound};

pub use bounds::check_level_distance_range;
pub(crate) use keys::LevelKey;
pub(crate) use peaks::Merged;
pub use peaks::{MAX_PEAKS_PER_SIDE, Peak, TrailPeaks};
pub use trail::{MAX_TRAIL_BPS, MAX_TRAILS_PER_MARKET, Trail};
pub(crate) use trail::{TrailRefused, stop_at, trail_reach};

use serde::{Deserialize, Serialize};

use crate::Fixed;

/// A position's take profit and stop loss, either absent. Left out of the encoding while absent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PositionLevels {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub take_profit: Option<Fixed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_loss: Option<Fixed>,
    /// From `V96`, the stop loss held as a trail, in place of a fixed one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trail: Option<Trail>,
    /// From `V97`, whether the stop loss is guaranteed (`guaranteed_stop`): set only with a stop loss.
    #[serde(default, rename = "guaranteed_stop", skip_serializing_if = "std::ops::Not::not")]
    pub guaranteed: bool,
    /// From `V102`, the premium rate a guaranteed stop was set at, in tenths of a bp, where its market's spec
    /// names a premium slope: the stop's premium rises with its distance (`guaranteed_stop`). Without it the
    /// spec's rate applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub premium_tenth_bps: Option<i64>,
    /// From `V112`, the order id the levels took when last set: their place in sequence order among the orders
    /// and closes a reopening fills (`pre_open`). Levels set before `V112` carry none and come first. The activation
    /// of `V116` gives such levels the sequence 0, which a reopening reads in the same way as none. In protocol
    /// version `V116` and later, every levels value therefore carries a sequence, which its leaf binds
    /// (`merkle::levels`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequence: Option<crate::types::OrderId>,
}

/// Which of a position's levels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum LevelKind {
    TakeProfit,
    StopLoss,
}

/// Why a position's levels were removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum LevelsRemoved {
    /// A client's order closed the whole position.
    Closed,
    /// A close-all closed the whole position.
    CloseAll,
    /// The take profit's fill closed the position.
    TakeProfit,
    /// The stop loss's fill closed the position.
    StopLoss,
    /// A close-out for margin closed the position.
    CloseOut,
    /// A weekend close-out closed the position.
    WeekendCloseOut,
    /// A split rounded the position to zero, or scaled a level to zero or past the input bound.
    Split,
    /// A fill turned the position to the other side.
    Reversed,
    /// The fill of the order naming them left no position on the order's side.
    NotOpened,
    /// A trailing stop an entry order's fill would attach found its market holding the most it may.
    TooManyTrails,
    /// A trailing stop an entry order's fill would attach found its first stop no valid price.
    TrailUnpriceable,
}

/// What a fill's booking is, which says why a full close removes the position's levels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FillCause {
    Order,
    CloseAll,
    Level(LevelKind),
    CloseOut,
    WeekendCloseOut,
}

impl PositionLevels {
    /// The levels `take_profit`, `stop_loss` and a trail of `trail_bps` name, or `None` when they name
    /// none. A named trail has not attached, so its `since` is zero.
    pub fn named(take_profit: Option<Fixed>, stop_loss: Option<Fixed>, trail_bps: Option<i64>) -> Option<Self> {
        let trail = trail_bps.map(Trail::named);
        (take_profit.is_some() || stop_loss.is_some() || trail.is_some()).then_some(PositionLevels {
            take_profit,
            stop_loss,
            trail,
            guaranteed: false,
            premium_tenth_bps: None,
            sequence: None,
        })
    }

    /// `named`, with the stop loss guaranteed when `guaranteed` is set and a stop loss is named.
    pub fn named_guaranteed(
        take_profit: Option<Fixed>,
        stop_loss: Option<Fixed>,
        trail_bps: Option<i64>,
        guaranteed: bool,
    ) -> Option<Self> {
        Self::named(take_profit, stop_loss, trail_bps)
            .map(|levels| PositionLevels { guaranteed: guaranteed && stop_loss.is_some(), ..levels })
    }

    /// Whether no level is set.
    pub fn is_empty(&self) -> bool {
        self.take_profit.is_none() && self.stop_loss.is_none() && self.trail.is_none()
    }

    /// These levels set over `held`: each level set here in place of `held`'s, and `held`'s other. A
    /// stop loss and a trail replace each other, so one named here removes `held`'s of either kind, and a stop
    /// loss keeps its guarantee with it.
    pub fn over(self, held: PositionLevels) -> PositionLevels {
        let names_stop = self.stop_loss.is_some() || self.trail.is_some();
        PositionLevels {
            take_profit: self.take_profit.or(held.take_profit),
            stop_loss: if names_stop { self.stop_loss } else { held.stop_loss },
            trail: if names_stop { self.trail } else { held.trail },
            guaranteed: if names_stop { self.guaranteed } else { held.guaranteed },
            premium_tenth_bps: if names_stop { self.premium_tenth_bps } else { held.premium_tenth_bps },
            sequence: held.sequence,
        }
    }

    /// The levels set here that `held` does not already hold: those a change sets anew or moves. A trail
    /// of the bps `held` already trails at is not moved, and keeps its best.
    pub fn moved_from(self, held: PositionLevels) -> PositionLevels {
        PositionLevels {
            take_profit: self.take_profit.filter(|level| held.take_profit != Some(*level)),
            stop_loss: self.stop_loss.filter(|level| held.stop_loss != Some(*level)),
            trail: self.trail.filter(|trail| held.trail.map(|held| held.bps) != Some(trail.bps)),
            guaranteed: self.guaranteed,
            premium_tenth_bps: None,
            sequence: None,
        }
    }

    /// The level of `kind`.
    pub fn get(&self, kind: LevelKind) -> Option<Fixed> {
        match kind {
            LevelKind::TakeProfit => self.take_profit,
            LevelKind::StopLoss => self.stop_loss,
        }
    }
}

impl FillCause {
    /// Why a full close by a fill of this cause removes the position's levels.
    pub(crate) fn removal(self) -> LevelsRemoved {
        match self {
            FillCause::Order => LevelsRemoved::Closed,
            FillCause::CloseAll => LevelsRemoved::CloseAll,
            FillCause::Level(LevelKind::TakeProfit) => LevelsRemoved::TakeProfit,
            FillCause::Level(LevelKind::StopLoss) => LevelsRemoved::StopLoss,
            FillCause::CloseOut => LevelsRemoved::CloseOut,
            FillCause::WeekendCloseOut => LevelsRemoved::WeekendCloseOut,
        }
    }
}

#[cfg(test)]
mod tests;
