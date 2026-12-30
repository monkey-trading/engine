//! Binary options, from `V107`: yes/no bets on where a market's index settles.
//!
//! A binary is a market whose spec names an underlying, a strike and an expiry (`BinarySpec`), listed by the engine
//! itself in daily and weekly ladders of strikes from the underlying's index and the operator's volatility level.
//! Its mark is the yes price, derived like an option series' and never quoted by a venue; the market is never
//! open to CFD trading, and a bet is placed through the order boundary, which turns a market order into a bought or
//! sold-back contract at the live quote.

mod book;
mod bounds;
mod caps;
mod events;
mod ladder;
mod list;
mod maths;
mod order;
mod params;
mod payouts;
mod quote;
mod reads;
mod schedule;
mod settle;
mod spec;
mod validate;
mod vol;
mod windows;

pub use book::{
    BinaryBook, FrozenModel, MIN_SET_INTERVAL_MS, SettlementWindow, UnderlyingWindows, VOID_MISSING_DIVISOR, VolLevel,
};
pub(crate) use bounds::spend_series_notices;
pub use events::{BinaryFilled, BinaryListed, BinarySettled};
pub use ladder::{
    Ladder, LadderRefusal, MAX_RUNGS_EACH_SIDE, daily_ladder, daily_step, grid_strikes, listing_deviation,
    rungs_each_side, weekly_ladder, weekly_step,
};
pub use list::{MAX_LADDER_STRIKES, MAX_LISTED};
pub use maths::{BinaryQuote, ExpiryPricing, QuoteRefusal, quote};
pub(crate) use order::BetSale;
pub use params::{
    BPS, BinaryExpiry, BinaryParams, BinaryUnderlying, DistanceTable, ExpiryKind, MAX_UNDERLYINGS, TailFloor,
};
pub use payouts::{BinaryPayoutProof, BinaryPayoutRow, PayoutsTree};
pub use reads::{BinaryCapacity, BinaryStanding};
pub use schedule::{EXPIRY_HOUR, is_expiry, next_expiry};
pub(crate) use settle::BinarySettlement;
pub use settle::MAX_BINARY_PAYOUTS_PER_COMMAND;
pub use spec::{BINARY_ID_BASE, BinarySpec};
pub use vol::VolChange;

#[cfg(test)]
mod tests;
