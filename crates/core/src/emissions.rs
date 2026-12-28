//! MONKEY emissions, from protocol `V19`: fixed ten-minute budgets shared pro rata by eligible
//! realised losses, halving every 26,280 periods (182.5 days), from the start the operator's signed
//! initialisation records.
//!
//! - **Periods** are the half-open windows `[start + n·PERIOD_MS, start + (n+1)·PERIOD_MS)` of
//!   sequenced time. A command stamped exactly at a boundary belongs to the later period.
//! - **Weight.** An account's weight in a period is the sum of its fills' loss magnitudes there,
//!   each `max(-realised_pnl, 0)` (liquidations included, the profit fee and financing not), and,
//!   from `V23`, of its cash in lieu splits' loss magnitudes (dividends not), less the debt the
//!   house wrote off for it there; from `V43` wins in the period do not offset — before `V43`
//!   weight is the net realised trading loss, the sum of the fills' `realised_pnl` with the same
//!   exclusions. From `V32`, the write-off a period's losses cannot absorb becomes a per-account
//!   emission debt, up to the weight the account earned and has not been charged for, and later
//!   loss weight pays the debt down before any of it earns weight again. A weight that is not
//!   positive counts as zero, and so does any weight of an account whose cash is negative at the
//!   period's cutoff, with no later backfill.
//! - **Boost.** From `V68` an account's weight, after the emission debt, grows by its volume tier's
//!   boost at the period's end (`volume_tier::benefits`), rounded down, before the budget is shared.
//! - **Owner.** From `V98` a sub-account's results and write-offs are its owner's: they join the owner's period
//!   result, so the owner's ledger carries the debt and the owner alone is entitled, and the owner's weight is
//!   forfeited while any of its accounts holds negative cash at the cutoff (`sub_accounts::standing`).
//! - **Budget.** Period `n`'s budget is the initial budget halved, rounded down, once for each whole
//!   26,280 periods before `n`; once it reaches zero it stays zero. The nominal maximum supply is
//!   `2 · 26,280 ·` the initial budget, and every budget and allocation rounds below it.
//! - **Allocation.** Each account with weight receives `floor(budget · weight / total weight)` base
//!   units. The remainder, and the whole budget of a period with no weight, is cancelled for good:
//!   nothing carries forward or is minted later.
//! - **Finality.** The first command at or after a period's end finalises it before it does
//!   anything else, so that command, and every effect it has, belongs to the next period. Periods
//!   no command fell in are cancelled in one step, however many there are.
//! - **Entitlements** are cumulative per account and only grow; each has a leaf of its own in the
//!   state tree, which the vault checks a claim against.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use alloy_primitives::{B256, U256};
use alloy_sol_types::SolValue;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::Fixed;
use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::machine::Continuation;
use crate::merkle::accumulator::Accumulator;
use crate::merkle::keccak;
use crate::params::MAX_RATE_BPS;
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MAX_STAMP_MS, Millis};

/// The length of one emission period: ten minutes.
pub const PERIOD_MS: Millis = 600_000;
/// Periods between halvings: 182.5 days of ten-minute periods.
pub const PERIODS_PER_HALVING: u64 = 26_280;
/// The largest initial period budget, in base units: the one whose nominal maximum supply,
/// `2 · PERIODS_PER_HALVING ·` the budget, still fits a `u128`.
pub const MAX_PERIOD_BUDGET: u128 = u128::MAX / (2 * PERIODS_PER_HALVING as u128);

/// An amount of MONKEY in token base units. Serializes as a decimal string, so no JSON client
/// loses precision.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct TokenUnits(pub u128);

/// The schedule the operator's initialisation records once.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct EmissionSchedule {
    /// When period 0 starts, in sequenced epoch milliseconds. Never earlier than the
    /// initialisation's own stamp.
    pub start_ms: Millis,
    /// Period 0's budget, in base units; later budgets halve from it.
    pub period_budget: TokenUnits,
}

/// Emissions once initialised: the schedule, the open period, and what finalised periods did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct Emissions {
    pub schedule: EmissionSchedule,
    /// The period losses accrue to: the one the last command fell in, or 0 before the start.
    pub period: u64,
    /// Base units allocated to accounts across every finalised period.
    pub entitled: TokenUnits,
    /// Base units cancelled across every finalised period: empty budgets and allocation remainders.
    pub cancelled: TokenUnits,
}

/// The close of a period under way across a command's units: the accounts weighed so far, committed by an accumulator
/// of their weights, which the engine holds while the close is under way (`Weighed`), with the weights' total, and the
/// budget allocated so far. The accumulator holds at most 32 hashes however many accounts the period weighed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EmissionClose {
    /// The period closing.
    pub(crate) open: u64,
    /// The period the sequenced time is in.
    pub(crate) current: u64,
    pub(crate) budget: TokenUnits,
    /// Each account with weight, in account order, by its leaf (`weight_leaf`), while the close runs unit by unit. A
    /// close `Engine::apply` runs whole, whose continuation nothing reads, keeps its weights in the engine alone and
    /// commits none here.
    pub(crate) weights: Accumulator,
    pub(crate) total: U256,
    pub(crate) allocated: TokenUnits,
}

/// The weights a period close has weighed, by their place in its accumulator: every one while the close runs in the
/// engine that weighed them, and in a micro-step's engine the one its witness gives. Run unit by unit, they come with
/// the accumulator they extend, which an allocation unit's continuation must hold (`Engine::admits`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Weighed {
    pub(crate) accumulator: Accumulator,
    /// The place of the first weight held.
    first: u64,
    /// The weights held, at their places from `first` on.
    weights: Vec<(AccountId, Fixed)>,
}

impl Weighed {
    /// The weight `one` alone, at `place`, with the accumulator it extends.
    pub(crate) fn one(accumulator: Accumulator, place: u64, one: (AccountId, Fixed)) -> Self {
        Weighed { accumulator, first: place, weights: vec![one] }
    }

    /// The weight at `place`, where it is held.
    pub(crate) fn get(&self, place: u64) -> Option<&(AccountId, Fixed)> {
        self.weights.get(usize::try_from(place.checked_sub(self.first)?).ok()?)
    }

    /// Every weight held, by place, and the place past the last.
    pub(crate) fn all(&self) -> (&[(AccountId, Fixed)], u64) {
        (&self.weights, self.end())
    }

    /// The place past the last weight held.
    pub(crate) fn end(&self) -> u64 {
        self.first + self.weights.len() as u64
    }

    /// Holds `weight` at `place`: after those held where it is the place past the last, else in place of them.
    fn push(&mut self, place: u64, weight: (AccountId, Fixed)) {
        if place != self.end() {
            (self.first, self.weights) = (place, Vec::new());
        }
        self.weights.push(weight);
    }
}

impl EmissionClose {
    /// Whether the close stays within its budget: no more allocated than the budget, and the allocation of `next`,
    /// the weight the allocation takes next where it is known, a positive weight at most the total whose share fits
    /// what the budget has left.
    pub(crate) fn allocatable(&self, next: Option<Fixed>) -> bool {
        let Some(left) = self.budget.0.checked_sub(self.allocated.0) else { return false };
        let fits =
            |weight: Fixed| weight.is_positive() && weight_units(weight) <= self.total && self.share(weight) <= left;
        next.is_none_or(fits)
    }

    /// The share of the budget `weight` of the total takes, rounded down: at most the budget, for a positive weight
    /// at most the total.
    fn share(&self, weight: Fixed) -> u128 {
        (U256::from(self.budget.0) * weight_units(weight) / self.total).to()
    }
}

/// An account's emission ledger from `V32`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct EmissionLedger {
    /// Loss weight the account earned that no write-off has been charged against.
    pub earned: Fixed,
    /// Write-off charged against earned weight, paid down by later loss weight before it earns.
    pub debt: Fixed,
}

/// An account's realised trading result in the open period.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct PeriodResult {
    /// The sum of its fills' realised PnL in USD, liquidations included, before the profit fee, and
    /// from `V23` of the cash in lieu its positions' splits realise.
    pub realised: Fixed,
    /// The sum of the loss magnitudes those results carry, each `max(-pnl, 0)`: a win adds nothing
    /// and does not offset a loss. Accumulated under every version so a period a `V43` activation
    /// crosses settles its earlier fills gross; only weight from `V43` reads it. Always serialized,
    /// so a snapshot's engine JSON reveals whether it predates the accumulator.
    #[serde(default)]
    pub losses: Fixed,
    /// The debt the house wrote off for it.
    pub written_off: Fixed,
}

impl fmt::Display for TokenUnits {
    /// The amount in base units, in decimal.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for TokenUnits {
    type Err = String;

    /// Parses decimal digits only: no sign, no leading zero, nothing past `u128::MAX`.
    /// Error cases:
    /// - empty, a character other than a digit, a leading zero, or a value past `u128::MAX`
    fn from_str(s: &str) -> Result<Self, String> {
        let canonical = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && (s == "0" || !s.starts_with('0'));
        canonical
            .then(|| s.parse().ok())
            .flatten()
            .map(TokenUnits)
            .ok_or_else(|| format!("invalid token amount {s:?}: expected base units in decimal digits"))
    }
}

impl Serialize for TokenUnits {
    /// As a decimal string.
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for TokenUnits {
    /// From a decimal string; see `FromStr`.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?.parse().map_err(serde::de::Error::custom)
    }
}

impl EmissionSchedule {
    /// The period `ts` falls in, or `None` before the start.
    pub fn period_at(&self, ts: Millis) -> Option<u64> {
        // Both stamps are at most `MAX_STAMP_MS`, so the difference fits.
        let elapsed = ts.checked_sub(self.start_ms).filter(|elapsed| *elapsed >= 0)?;
        Some((elapsed / PERIOD_MS) as u64)
    }

    /// When `period` ends, and the next begins.
    pub fn period_end(&self, period: u64) -> Millis {
        // Periods are only ever counted up to the latest stamp, so the end fits a `Millis`.
        self.start_ms + (period as Millis + 1) * PERIOD_MS
    }

    /// `period`'s budget in base units: the initial budget halved once per whole
    /// `PERIODS_PER_HALVING` before it, rounded down, and zero from the 128th halving on.
    pub fn budget(&self, period: u64) -> u128 {
        u32::try_from(period / PERIODS_PER_HALVING)
            .ok()
            .and_then(|halvings| self.period_budget.0.checked_shr(halvings))
            .unwrap_or(0)
    }

    /// The sum of the budgets of the periods from `first` up to, not including, `end`, one step per
    /// halving the range spans.
    pub fn budgets(&self, first: u64, end: u64) -> u128 {
        let mut total = 0;
        let mut period = first;
        while period < end {
            let budget = self.budget(period);
            if budget == 0 {
                break;
            }
            let next = (period / PERIODS_PER_HALVING + 1).saturating_mul(PERIODS_PER_HALVING).min(end);
            // Every budget sum is at most the nominal supply, which `MAX_PERIOD_BUDGET` keeps in a `u128`.
            total += budget * u128::from(next - period);
            period = next;
        }
        total
    }

    /// The nominal maximum supply: `2 · PERIODS_PER_HALVING ·` the initial budget, the ceiling every
    /// scheduled budget sums below.
    pub fn nominal_supply(&self) -> u128 {
        2 * u128::from(PERIODS_PER_HALVING) * self.period_budget.0
    }

    /// Checks the schedule against the time it is initialised at.
    /// Error cases:
    /// - a start before `now`, or past the latest stamp the engine accepts
    /// - a zero budget, or one above `MAX_PERIOD_BUDGET`
    fn validate(&self, now: Millis) -> Result<(), String> {
        if self.start_ms < now {
            return Err(format!("emissions start {} is before the sequenced time {now}", self.start_ms));
        }
        if self.start_ms > MAX_STAMP_MS {
            return Err(format!("emissions start {} is past the latest stamp", self.start_ms));
        }
        if self.period_budget.0 == 0 || self.period_budget.0 > MAX_PERIOD_BUDGET {
            return Err(format!("period budget {} is outside 1 to {MAX_PERIOD_BUDGET}", self.period_budget));
        }
        Ok(())
    }
}

impl PeriodResult {
    /// The ABI encoding this result's leaf hashes: its realised PnL and written-off debt, and
    /// from `V43` the gross losses between them. The destructure names every field, so a field
    /// added to `PeriodResult` fails to compile until this encoding holds it.
    pub(crate) fn leaf_encoding(&self, version: ProtocolVersion) -> Vec<u8> {
        let PeriodResult { realised, losses, written_off } = self;
        if version >= ProtocolVersion::V43 {
            (realised.raw(), losses.raw(), written_off.raw()).abi_encode()
        } else {
            (realised.raw(), written_off.raw()).abi_encode()
        }
    }

    /// The losses a period's weight and its write-off's absorption read: the gross loss, each
    /// fill's `max(-realised_pnl, 0)`, from `V43` — accumulated under every version, so a period
    /// a `V43` activation crosses still counts its earlier fills — the net realised loss before
    /// it.
    fn losses_at(&self, version: ProtocolVersion) -> Fixed {
        if version >= ProtocolVersion::V43 { self.losses } else { (-self.realised).max(Fixed::ZERO) }
    }

    /// The account's weight: its losses in the period (see `losses_at`) less what the house wrote
    /// off, or zero.
    fn weight(&self, version: ProtocolVersion) -> Fixed {
        (self.losses_at(version) - self.written_off).max(Fixed::ZERO)
    }
}

impl Engine {
    /// Emissions, once initialised.
    pub fn emissions(&self) -> Option<&Emissions> {
        self.emissions.as_ref()
    }

    /// Each account's realised result in the open period.
    pub fn period_results(&self) -> &BTreeMap<AccountId, PeriodResult> {
        &self.period_results
    }

    /// `account`'s cumulative entitlement in base units.
    pub fn entitlement(&self, account: AccountId) -> TokenUnits {
        self.entitlements.get(&account).copied().unwrap_or_default()
    }

    /// Every account's cumulative entitlement in base units.
    pub fn entitlements(&self) -> &BTreeMap<AccountId, TokenUnits> {
        &self.entitlements
    }

    /// `account`'s emission debt from `V32`: write-off charged against loss weight it earned, which
    /// later loss weight pays down before the account earns again.
    pub fn emission_debt(&self, account: AccountId) -> Fixed {
        self.emission_ledgers.get(&account).map_or(Fixed::ZERO, |ledger| ledger.debt)
    }

    /// The loss weight `account` earned that no write-off has been charged against, from `V32`.
    pub fn emission_earned(&self, account: AccountId) -> Fixed {
        self.emission_ledgers.get(&account).map_or(Fixed::ZERO, |ledger| ledger.earned)
    }

    /// Records the schedule, once, under `V19` or later.
    /// Error cases:
    /// - before `V19`, or once emissions are initialised
    /// - a schedule that fails its checks at the sequenced time (see `EmissionSchedule::validate`)
    pub(crate) fn init_emissions(&mut self, schedule: &EmissionSchedule) -> Result<(), String> {
        if self.protocol_version < ProtocolVersion::V19 {
            return Err(format!("emissions need protocol {:?}", ProtocolVersion::V19));
        }
        if self.emissions.is_some() {
            return Err("emissions are already initialised".into());
        }
        schedule.validate(self.now)?;
        self.emissions = Some(Emissions {
            schedule: *schedule,
            period: 0,
            entitled: TokenUnits::default(),
            cancelled: TokenUnits::default(),
        });
        Ok(())
    }

    /// Adds a fill's realised PnL and any debt written off to `account`'s result in the open period, from
    /// `V98` its standing account's (`Engine::standing`), once emissions have started. From `V32` that is
    /// judged at the enclosing command's stamp, not at the boundary a corporate catch-up has rewound the clock
    /// to. The fill's loss magnitude joins the result's gross losses with every version, so a period that a
    /// `V43` activation crosses still settles its earlier fills at their gross weight; only `V43` weight reads
    /// them.
    pub(crate) fn record_period_result(&mut self, account: AccountId, realised: Fixed, written_off: Fixed) {
        let at = if self.protocol_version >= ProtocolVersion::V32 { self.command_ms } else { self.now };
        let started = self.emissions.as_ref().is_some_and(|emissions| at >= emissions.schedule.start_ms);
        if started && !(realised.is_zero() && written_off.is_zero()) {
            let standing = self.standing(account);
            let result = self.period_results.entry(standing).or_default();
            result.realised += realised;
            result.losses += (-realised).max(Fixed::ZERO);
            result.written_off += written_off;
        }
    }

    /// From `V32`: the part of `result`'s write-off that its losses cannot absorb (see
    /// `PeriodResult::losses_at`) becomes `account`'s emission debt, up to the weight it earned
    /// and has not been charged for. `weight` (zero for negative cash at the cutoff) then pays the
    /// debt down, and what is left earns. Returns that weight. Total debt charged never exceeds
    /// total weight earned.
    fn settle_emission_ledger(&mut self, account: AccountId, result: &PeriodResult, weight: Fixed) -> Fixed {
        let version = self.protocol_version;
        let mut ledger = self.emission_ledgers.remove(&account).unwrap_or_default();
        let unabsorbed = (result.written_off - result.losses_at(version)).max(Fixed::ZERO);
        let charged = unabsorbed.min(ledger.earned);
        let paid = weight.min(ledger.debt + charged);
        let earning = weight - paid;
        ledger.earned += earning - charged;
        ledger.debt += charged - paid;
        if ledger != EmissionLedger::default() {
            self.emission_ledgers.insert(account, ledger);
        }
        earning
    }

    /// `weight` grown by `account`'s tier's emissions boost at `period_end`, from `V68`: the boost's
    /// share of it added, rounded down; before `V68`, or for no weight, `weight` itself.
    fn boosted(&self, account: AccountId, weight: Fixed, period_end: Millis) -> Fixed {
        if !weight.is_positive() {
            return weight;
        }
        match self.emissions_boost_bps(account, period_end) {
            0 => weight,
            boost_bps => weight.mul_bps(MAX_RATE_BPS + boost_bps),
        }
    }

    /// Whether a command stamped `ts` would close the open period (`open_emission_close`).
    pub(crate) fn emission_close_due(&self, ts: Millis) -> bool {
        self.emissions
            .as_ref()
            .is_some_and(|emissions| emissions.schedule.period_at(ts).is_some_and(|current| current > emissions.period))
    }

    /// The close of the open period, once the sequenced time has passed its end: it allocates the period's budget to
    /// the accounts with weight at their cash now (`weigh_emission`, `allocate_emission`), cancels the remainder and
    /// every later period the time has passed with no command (`close_emission`). It runs before anything else the
    /// command does.
    pub(crate) fn open_emission_close(&self) -> Option<EmissionClose> {
        let emissions = self.emissions.as_ref()?;
        let (schedule, open) = (emissions.schedule, emissions.period);
        let current = schedule.period_at(self.now).filter(|current| *current > open)?;
        let budget = TokenUnits(schedule.budget(open));
        let weights = Accumulator::default();
        Some(EmissionClose { open, current, budget, weights, total: U256::ZERO, allocated: TokenUnits(0) })
    }

    /// Holds `account`'s `weight` alone, at `place` among the weights the period close `continuation` runs weighed,
    /// with the accumulator that close holds, as a micro-step's witness gives the one its unit allocates: for a test
    /// that writes a continuation by hand.
    #[doc(hidden)]
    pub fn hold_emission_weight(&mut self, continuation: &Continuation, place: u64, account: AccountId, weight: Fixed) {
        let close = continuation.program.locals.emission.as_ref();
        let accumulator = close.map(|close| close.weights.clone()).unwrap_or_default();
        self.emission_weights = Weighed::one(accumulator, place, (account, weight));
    }

    /// Weighs `account`'s `result` in the closing period, taken from the open results, into `close`, committing its
    /// weight to the close's accumulator when `commit`: a close run unit by unit, whose continuation each claim hashes.
    pub(crate) fn weigh_emission(
        &mut self,
        account: AccountId,
        result: &PeriodResult,
        close: &mut EmissionClose,
        commit: bool,
    ) {
        let version = self.protocol_version;
        let period_end = self.emissions.as_ref().expect("a close is open").schedule.period_end(close.open);
        // From `V98` an owner's weight is forfeited while any of its accounts holds negative cash.
        let negative_cash = self.standing_negative_cash(account);
        // Weight forfeited for negative cash pays no debt, while a new write-off still adds to it.
        let weight = if negative_cash { Fixed::ZERO } else { result.weight(version) };
        let weight =
            if version >= ProtocolVersion::V32 { self.settle_emission_ledger(account, result, weight) } else { weight };
        let weight = self.boosted(account, weight, period_end);
        if weight.is_positive() {
            close.total += weight_units(weight);
            let held = &mut self.emission_weights;
            if commit {
                held.push(close.weights.len(), (account, weight));
                close.weights.push(weight_leaf(account, weight));
                held.accumulator = close.weights.clone();
            } else {
                held.push(held.end(), (account, weight));
            }
        }
    }

    /// Allocates `account`'s share of the closing period's budget by its `weight` of `close`'s total. Returns the
    /// amount, at most the budget, as the weight is at most the total.
    pub(crate) fn allocate_emission(
        &mut self,
        account: AccountId,
        weight: Fixed,
        close: &EmissionClose,
        events: &mut Events,
    ) -> u128 {
        let amount = close.share(weight);
        self.entitlements.entry(account).or_default().0 += amount;
        events.push(Event::EmissionAllocated { account, period: close.open, weight, amount: TokenUnits(amount) });
        amount
    }

    /// Closes the period `close` allocated: cancels what it left and every later period the time passed with no
    /// command, and moves the open period on.
    pub(crate) fn close_emission(&mut self, close: &EmissionClose, events: &mut Events) {
        let schedule = self.emissions.as_ref().expect("a close is open").schedule;
        let (open, current, allocated) = (close.open, close.current, close.allocated.0);
        let dust = close.budget.0 - allocated;
        let skipped = schedule.budgets(open + 1, current);
        events.push(Event::EmissionPeriodClosed {
            period: open,
            budget: close.budget,
            allocated: TokenUnits(allocated),
            cancelled: TokenUnits(dust),
        });
        if current > open + 1 {
            events.push(Event::EmissionPeriodsCancelled {
                first: open + 1,
                last: current - 1,
                cancelled: TokenUnits(skipped),
            });
        }
        self.emission_weights = Weighed::default();
        let emissions = self.emissions.as_mut().expect("read above");
        emissions.period = current;
        emissions.entitled.0 += allocated;
        emissions.cancelled.0 += dust + skipped;
    }
}

/// The leaf of `account`'s `weight` in a close's accumulator: keccak-256 of the address and the weight's raw `i128`,
/// big-endian, 36 bytes, which no node's 65 bytes can be.
#[doc(hidden)]
pub fn weight_leaf(account: AccountId, weight: Fixed) -> B256 {
    keccak(&[&account.0, &weight.raw().to_be_bytes()])
}

/// A positive weight as an unsigned integer: weights are positive `i128`s, so their sum fits 2^160 and its product
/// with a budget 2^256.
fn weight_units(weight: Fixed) -> U256 {
    U256::from(weight.raw().unsigned_abs())
}
