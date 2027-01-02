//! Deterministic core of the house: a single-threaded state machine that turns sequenced commands
//! into events.
//!
//! The protocol:
//! - The house takes the other side of every trade. There is no order book, and from `V95` outside
//!   capital enters only as senior notes, which earn a coupon and no share of the house's profit.
//!   House exposure is capped per market and in total as a fraction of house NAV, from `V6` with a
//!   fixed dollar floor under each cap.
//! - Fills happen at once at a multi-venue index mid. Before `V52` normal size pays no spread and
//!   very large positions pay fixed-bps size spreads, which widen under stress. From `V52` every
//!   fill pays its market's size spread, in tenths of a bp, on the slice that closes a position as
//!   on the slice that grows it, no band is below its class's floor, and a listed market's spread
//!   and margin bands move only after a seven-day notice, within bounds set by its launch bands.
//! - Losers pay nothing; winners pay a fee on realised profit, flat before `V55` and from it falling
//!   with how long the position was held, from the whole gain to the flat fee. Positions held
//!   overnight pay or receive CFD financing.
//! - Margin is shared across the account at professional-client leverage, with close-out at 50% and
//!   negative balance protection. From `V6`, close-outs also follow financing and parameter or
//!   listing changes.
//! - RWA markets keep venue hours; nothing fills while a market is closed.
//! - Rules are versioned, and a log activates each version at a recorded seq. From `V3`, orders,
//!   cancels, and withdrawals are authorised as the log's client auth records: by the account's
//!   EIP-712 signature, next nonce, and expiry, or, in dev logs only, unsigned, except under `V24` and from `V26`, which refuse an unsigned request whatever
//!   the log records. From `V41`, one
//!   account-signed registration also authorises a short-lived session key to place and cancel
//!   orders on the key's own nonce sequence; withdrawals keep requiring the account key. From
//!   `V5`, every
//!   rounding in position accounting favours the house, so no sequence of fills realises more than
//!   its exact PnL. From `V8`, the operator signs admin commands as clients sign requests, with the
//!   key the log records, once anything is credited, and one command makes every market
//!   reduce-only. From `V11`, a toxicity score is the notional-weighted average of its account's
//!   markouts, to nine decimals of a bp, each scored only at an index valid when it is scored.
//! - Accounts hold USD. From `V7`, a market may be quoted in another currency: it accrues PnL in it,
//!   converts to USD at its FX market's index, and has no price while that FX market has none.
//! - From `V9`, the state root is a sparse Merkle tree over accounts, positions, markets, and the
//!   rest of the state, so a checkpoint rehashes only what changed, and an account's balance and
//!   positions can be proven against a posted root.
//! - From `V10`, every spread charge and margin requirement rounds up against the trader, though a
//!   sell's spread stops a unit short of the price.
//! - From `V12`, each command first processes every index that changed without a price update, so
//!   every fill and check uses the index the quotes give at its sequenced time, and a venue quote
//!   stamped ahead of that time counts at once.
//! - From `V13`, an open, priced market's stress level is re-evaluated before every fill and after
//!   every command, over a trailing move window, with divergence triggers scaled to each market's
//!   bound.
//! - From `V14`, no market accrues financing without a benchmark rate, and once any benchmark has
//!   one no market is listed onto a benchmark without; each account's resting orders are capped, a
//!   resting order that may add risk meets its market's minimum notional, and placing one checks
//!   only that order against the live price.
//! - From `V15`, a resting order that can only reduce the account's position in its market —
//!   opposite side, quantity at most the position — skips the minimum-notional check, as a
//!   reduce-only order does, so any position can be closed with a plain order.
//! - From `V16`, parameters that set a smaller toxicity memory clamp every account's toxicity
//!   history to it, so a lowered memory already weighs the next markout against no more history
//!   than the memory, instead of that markout still weighing the history the account built.
//! - From `V17`, reopening a market keeps its trailing move window: prices observed within the
//!   window before a halt still count after the reopening, so a move across a halt shorter than
//!   the window raises fast-move stress as it would without the halt.
//! - From `V19`, once the operator's signed initialisation records a start and a budget, MONKEY
//!   emissions share each ten-minute period's fixed budget pro rata by the accounts' realised
//!   losses, less debt written off — each fill's loss magnitude from `V43`, with wins in the period
//!   not offsetting; the net realised loss before it — halve the budget every 182.5 days, cancel
//!   what no account is allocated, and keep each account's cumulative entitlement in the state tree
//!   for the vault to mint against.
//! - From `V21`, a quote prices a market only from within one open session: it is refused unless
//!   the market stays open from its stamp to its sequencing, and dropped after any closure; a market
//!   may price from futures contracts, its index the front contract's median plus a roll adjustment
//!   that takes the gap between the contracts at each roll.
//! - From `V23`, the signed operator schedules stock dividends and splits, and index dividend
//!   points, before the previous close; holdings at that close receive the adjustment at the
//!   ex-date open, before opening execution, in order with missed financing. Splits round each
//!   scaled price once and settle rounded-off position fractions in cash, and a failed split
//!   blocks its market.
//! - From `V54`, the toxicity score only worsens a price: each fill's markout is the index's move in
//!   its favour 5 s later, in units of its market's markout spread; the score is how many standard
//!   errors an account's decayed, size-capped edge sits above zero, its tiers add spread from 20
//!   decayed fills, and quantity a closing fill matches at the same index within the horizon scores
//!   nothing, so round trips cannot dilute it.
//! - From `V59`, an account's volume tier, earned with the volume it counts over 30 days, sets how much
//!   size it trades in each market's first spread band; volume counts only once an opening has been
//!   held 60 s, and a round trip counts nothing. From `V61` an activation over parameters set before
//!   `V59` takes `launch_volume_tiers` as the launch table the bounds measure from, and a closing lot
//!   joins another only when the order of their units does not matter.

// The protocol tests' harness names the crate `engine_core`; the level index's exactness test runs it.
#[cfg(test)]
extern crate self as engine_core;
#[cfg(test)]
#[path = "../tests/common/mod.rs"]
mod common;

pub mod access;
pub mod account;
mod admin;
pub mod auth;
pub mod awards;
pub mod benchmark;
pub mod binary;
pub mod bounds;
mod canonical;
pub mod carry;
pub mod close_spread;
mod closeout;
mod closeout_index;
#[cfg(feature = "closeout-oracle")]
pub use closeout_index::{CloseoutCoverage, CloseoutOracle};
pub mod command;
pub mod corporate;
mod custody_indexes;
mod derived;
pub use derived::DerivedOutput;
pub mod deposits;
pub mod eip712;
pub mod election;
pub mod emissions;
pub mod engine;
pub use engine::{Engine, SequenceError};
pub mod event;
mod execution;
pub use execution::{
    MultiPreview, MultiPreviewLeg, MultiRefusal, OrderPreview, PreviewFill, Quote, Quoter, ReopeningWait,
};
pub mod financing;
pub mod fixed;
pub use fixed::Fixed;
mod funds;
pub mod futures;
pub mod governance;
pub mod guaranteed_stop;
pub mod guest;
pub mod holding_fee;
mod hot_indexes;
pub mod house_loss;
pub mod hybrid;
pub mod inputs;
pub mod knock_out;
pub mod lazy;
pub mod levels;
pub mod listing_bounds;
pub mod lodged;
pub mod machine;
pub mod market;
mod markouts;
pub use markouts::index_markout_bps;
mod marks;
pub mod merkle;
pub mod notes;
pub mod notice;
pub mod operator_bounds;
pub mod operator_faults;
pub mod options;
pub mod params;
pub mod portfolio;
pub mod pre_open;
pub mod price;
pub mod protocol;
pub mod request_limits;
pub mod session;
pub mod session_keys;
pub mod spread_tier;
pub mod staking;
pub use staking::{Staking, StakingConfig, UsdcUnits};
pub mod stress;
pub mod sub_accounts;
pub mod toxicity;
mod tracked;
pub mod turns;
pub mod types;
pub mod volume_tier;
pub mod weekend;
pub mod withdrawal;
pub mod witness;
