//! Volume tiers, from `V59`: an account earns a tier from its counted volume over the last
//! `WINDOW_DAYS` UTC days of sequenced time, and a higher tier trades more size at the best price.
//! Every account starts at tier 0.
//!
//! - **Counting** (`book`). Opening notional is pending until it has been held `MIN_HOLD_MS`, then
//!   counts on the UTC day it matures. A close consumes the position's pending notional newest first,
//!   and that part counts on neither fill. A close of matured notional counts on the closing fill's
//!   day once the toxicity score's horizon has passed, unless the account reopens it at the same
//!   index within the horizon, a round trip (`toxicity`): the quantity reopened is matured again and
//!   counts nothing on either fill. The book keeps each close's leg as the score does, so a reopening
//!   at another index uses it up as the score does. A close-out, which no round trip matches, counts at once. Only
//!   counted volume reaches a tier, so pending volume never grants a benefit.
//! - **Tiers.** A day counts toward a tier at most its threshold over its day divisor, and the tier is
//!   the highest whose capped sum over the window reaches its threshold; tier 0 needs nothing.
//! - **Best price.** An account's first spread band ends at its tier's share of its market's first
//!   bound, rounded down, and at most the second bound. No tier changes a spread rate.
//! - **Earned leverage** (`leverage`), from `V64`. A tier's margin floor raises each margin band of
//!   the account's initial requirement to at least the floor; close-outs read the market's bands.
//! - **Margin discount** (`leverage`), from `V106`. A tier takes a share off every margin band of the account's
//!   initial requirement, so a higher tier opens at more than the market's own leverage, never below a weekend
//!   margin and never more than the close-out level in force leaves; close-outs read the market's bands.
//! - **Request and order limits** (`limits`), from `V66`. A tier's resting-order limit caps the orders an
//!   account rests at once, and its request rate is what the node admits the account's signed requests at.
//! - **Benefits** (`benefits`), from `V68`. Tiers 2 and 3 take a share off the base profit fee and the
//!   financing markup, and tiers 1 to 3 add a share to the account's emission weight.
//! - **Bounds** (`bounds`). The table moves only after a seven-day notice, or by a vote while rotation
//!   is on: the same number of tiers, thresholds and day divisors at or above launch, shares at or
//!   below launch, from `V64` margin floors at or above launch, from `V66` limits and rates at or below
//!   launch, from `V68` discounts and boosts at or below launch and never falling with the tier, and in
//!   every listed market each tier's spread at every notional from its launch spread to twice it,
//!   against which a listing's spread bands are checked too. From `V61` a ceiling adoption's bound
//!   first listing is checked when it is adopted as well as when it is listed.
//! - **Activation.** Parameters that name no table take `launch_volume_tiers`, and every account
//!   starts at tier 0 with no counted volume; every position held then is pending for its first
//!   `MIN_HOLD_MS`, as no record says which of its units were held that long. From `V61` the launch
//!   table recorded is `launch_volume_tiers`, whatever table the parameters name. Activation is refused
//!   over a listing outside a tier's bound, and a market's first listing is held to the same bound at
//!   its own bands.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::engine::Engine;
use crate::fixed::Rounding;
use crate::market::{banded, is_zero_bps};
use crate::protocol::ProtocolVersion;
use crate::spread_tier::SpreadTier;
use crate::types::{AccountId, MarketId, Millis};

mod book;
pub(crate) use book::ClosedOut;
pub use book::{AccountVolume, ClosingLot, DayVolume, EarlyCount, MAX_CLOSING_LOTS, MAX_OPENING_LOTS, OpeningLot};
mod benefits;
pub(crate) use benefits::names_benefits;
pub use benefits::{ACTIVATION_EMISSIONS_BOOSTS_BPS, ACTIVATION_FEE_DISCOUNTS_BPS, ACTIVATION_FINANCING_DISCOUNTS_BPS};
mod bounds;
pub(crate) use bounds::spend_volume_tier_notice;
mod leverage;
pub use leverage::{ACTIVATION_MARGIN_FLOORS_BPS, TierMargin};
pub(crate) use leverage::{check_margin_discounts, names_margin_discounts};
mod limits;
pub(crate) use limits::names_limits;
pub use limits::{
    ACTIVATION_MAX_RESTING_ORDERS, ACTIVATION_REQUESTS_PER_SECOND, MAX_REQUESTS_PER_SECOND, RequestLimit,
};

/// How long opening notional is held before it counts: 60 s of sequenced time.
pub const MIN_HOLD_MS: Millis = 60_000;
/// The UTC days of sequenced time counted volume is kept for, the current one included.
pub const WINDOW_DAYS: usize = 30;
/// The most days an account's volume book holds: a catch-up keeps the window ending on its boundary's day, then counts
/// a close-out on its command's later day, up to `MAX_CATCH_UP_BOUNDARIES` daily rollovers on.
pub const MAX_VOLUME_DAYS: usize = WINDOW_DAYS + crate::corporate::MAX_CATCH_UP_BOUNDARIES + 2;
/// A UTC day of sequenced time.
pub const DAY_MS: Millis = 24 * 60 * 60 * 1000;
/// The most tiers a table may hold.
pub const MAX_VOLUME_TIERS: usize = 8;
/// The largest best-price share a tier may have: ten times the first bound.
const MAX_SHARE_BPS: i64 = 100_000;
/// The largest margin floor a tier may have: 100%.
const MAX_MARGIN_FLOOR_BPS: i64 = 10_000;

/// Whether a tier's value is its default, which the encoding leaves out.
fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

/// One volume tier: the counted volume that reaches it, how many days that takes, and its benefit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct VolumeTier {
    /// The counted volume over the window, in USD, that reaches the tier; zero for tier 0.
    pub threshold: Fixed,
    /// A day counts at most `threshold / day_divisor` towards the tier, so it takes counted volume on
    /// at least this many days; 1 for tier 0.
    pub day_divisor: i64,
    /// Where the account's first spread band ends, in bps of its market's first bound.
    pub best_price_share_bps: i64,
    /// From `V64`, the least rate each margin band charges in the account's initial requirement, in
    /// bps (`leverage`); zero for none, and left out of the encoding then.
    #[serde(default, skip_serializing_if = "is_zero_bps")]
    pub margin_floor_bps: i64,
    /// From `V66`, the resting orders an account at this tier may hold at once, replacing the
    /// parameters' cap (`limits`); zero for none named, and left out of the encoding then.
    #[serde(default, skip_serializing_if = "is_default")]
    pub max_resting_orders: usize,
    /// From `V66`, the signed requests a second the node admits from an account at this tier
    /// (`limits`); zero for none named, and left out of the encoding then.
    #[serde(default, skip_serializing_if = "is_default")]
    pub requests_per_second: u32,
    /// From `V68`, the share of the base profit fee the tier takes off, in bps (`benefits`); zero for
    /// none, and left out of the encoding then.
    #[serde(default, skip_serializing_if = "is_default")]
    pub fee_discount_bps: i64,
    /// From `V68`, the share of a position's financing markup the tier takes off, in bps (`benefits`);
    /// zero for none, and left out of the encoding then.
    #[serde(default, skip_serializing_if = "is_default")]
    pub financing_discount_bps: i64,
    /// From `V68`, the share the tier adds to an account's emission weight, in bps (`benefits`): 2,500
    /// weighs 1.25 times; zero for none, and left out of the encoding then.
    #[serde(default, skip_serializing_if = "is_default")]
    pub emissions_boost_bps: i64,
    /// From `V106`, the share the tier takes off every margin band of the account's initial requirement, in
    /// bps (`leverage`); zero for none, and left out of the encoding then.
    #[serde(default, skip_serializing_if = "is_default")]
    pub margin_discount_bps: i64,
}

/// An account's volume as the account read gives it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct VolumeStanding {
    /// The tier the account trades at now.
    pub tier: usize,
    /// The volume counted over the window, in USD.
    pub matured: Fixed,
    /// The notional waiting to count, in USD: opening notional held under `MIN_HOLD_MS`, and closes
    /// within the round-trip horizon.
    pub pending: Fixed,
    /// Each tier's progress, tier 0 first.
    pub progress: Vec<TierProgress>,
    /// Where each market's first spread band ends for the account, in USD; a market with a single
    /// band is left out.
    pub best_price_bounds: BTreeMap<MarketId, Fixed>,
    /// From `V66`, the resting orders the tier lets the account hold, where the table names a limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_resting_orders: Option<usize>,
    /// From `V66`, the signed requests a second the tier lets the node admit, where the table names one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requests_per_second: Option<u32>,
    /// From `V68`, the share of the base profit fee the tier takes off, in bps.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fee_discount_bps: Option<i64>,
    /// From `V68`, the share of a position's financing markup the tier takes off, in bps.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub financing_discount_bps: Option<i64>,
    /// From `V68`, the share the tier adds to the account's emission weight, in bps.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub emissions_boost_bps: Option<i64>,
    /// From `V106`, the share the tier takes off every margin band of the account's initial requirement now, in
    /// bps: the table's, at most what the close-out level in force leaves.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub margin_discount_bps: Option<i64>,
}

/// How far an account is towards one tier.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct TierProgress {
    /// The counted volume the tier's day cap admits, which reaches it at its threshold.
    pub capped: Fixed,
    /// The days in the window whose counted volume reaches the tier's day cap.
    pub days: usize,
}

/// A market's spread bands as one account pays them: its first band ends at the account's
/// best-price bound.
#[derive(Clone, Copy, Debug)]
pub struct AccountBands<'a> {
    tiers: &'a [SpreadTier],
    first_up_to: Option<Fixed>,
}

impl<'a> AccountBands<'a> {
    /// `tiers` with the first band ending at `share_bps` of its bound, rounded down, and at most the
    /// second band's bound; a table of one band is unchanged. A share above the whole bound never takes
    /// it past the larger of the bound and `Fixed::MAX_INPUT` of notional, so it is never larger than a
    /// bound a listing could name beside it.
    pub fn new(tiers: &'a [SpreadTier], share_bps: i64) -> Self {
        let first_up_to = match tiers {
            [first, second, ..] => first.up_to.map(|bound| {
                let (share, ceiling) = (Fixed::from_raw(share_bps.into()), bound.max(Fixed::MAX_INPUT));
                let scaled = bound.checked_mul_div(share, Fixed::from_raw(10_000), Rounding::Down);
                let scaled = scaled.map_or(ceiling, |scaled| scaled.min(ceiling));
                second.up_to.map_or(scaled, |next| scaled.min(next))
            }),
            _ => tiers.first().and_then(|tier| tier.up_to),
        };
        AccountBands { tiers, first_up_to }
    }

    /// `tiers` as an account at `share` pays them (`new`), or as listed with no share.
    pub(crate) fn at(tiers: &'a [SpreadTier], share: Option<i64>) -> Self {
        match share {
            Some(share) => AccountBands::new(tiers, share),
            None => AccountBands { tiers, first_up_to: tiers.first().and_then(|tier| tier.up_to) },
        }
    }

    /// Each band's bound and rate, in tenths of a bp.
    fn bands(&self) -> impl Iterator<Item = (Option<Fixed>, i64)> + Clone + 'a {
        let first_up_to = self.first_up_to;
        self.tiers
            .iter()
            .enumerate()
            .map(move |(at, tier)| (if at == 0 { first_up_to } else { tier.up_to }, tier.tenth_bps()))
    }

    /// The cost of moving from notional `from` to `to` through the bands, as `spread_staircase`
    /// prices it.
    pub fn staircase(&self, from: Fixed, to: Fixed, rounding: Rounding) -> Fixed {
        banded(self.bands(), from, to, |slice, rate| slice.mul_tenth_bps_rounded(rate, rounding))
    }

    /// Where the first band ends; `None` for a table of one band.
    pub fn best_price_bound(&self) -> Option<Fixed> {
        self.first_up_to.filter(|_| self.tiers.len() > 1)
    }

    /// The bands' bounds, strictly increasing: a second band the first now reaches the end of is
    /// left out.
    pub fn bounds(&self) -> Vec<Fixed> {
        let mut bounds: Vec<Fixed> = Vec::with_capacity(self.tiers.len());
        for bound in self.bands().filter_map(|(up_to, _)| up_to) {
            if bounds.last().is_none_or(|last| bound > *last) {
                bounds.push(bound);
            }
        }
        bounds
    }

    /// The bands as a table, for comparing rates at every notional.
    pub fn tiers(&self) -> Vec<SpreadTier> {
        let mut tiers = self.tiers.to_vec();
        if let Some(first) = tiers.first_mut() {
            first.up_to = self.first_up_to;
        }
        tiers
    }
}

/// The table `V59` activates with where the parameters name none: tier 0 at a quarter of the first
/// bound, then $1M over two days or more at half, $25M over five days at the whole bound, and $250M
/// over ten days at two and a half times it.
pub fn launch_volume_tiers() -> Vec<VolumeTier> {
    [(0, 1, 2_500), (1_000_000, 2, 5_000), (25_000_000, 5, 10_000), (250_000_000, 10, 25_000)]
        .into_iter()
        .map(|(usd, day_divisor, best_price_share_bps)| VolumeTier {
            threshold: Fixed::from_int(usd),
            day_divisor,
            best_price_share_bps,
            margin_floor_bps: 0,
            max_resting_orders: 0,
            requests_per_second: 0,
            fee_discount_bps: 0,
            financing_discount_bps: 0,
            emissions_boost_bps: 0,
            margin_discount_bps: 0,
        })
        .collect()
}

/// Checks a tier table: none, or at most `MAX_VOLUME_TIERS` tiers, the first needing nothing (a zero
/// threshold and a day divisor of 1), thresholds strictly ascending up to `Fixed::MAX_INPUT`, day
/// divisors from 1 to `WINDOW_DAYS`, shares from 1 to 100000 bps that never fall with the tier, and
/// margin floors from 0 to 10000 bps that never rise with it, and resting-order limits and request rates
/// that are named for every tier or none, in 1..=1000 and 1..=`MAX_REQUESTS_PER_SECOND`,
/// and never fall with it, and fee discounts, financing discounts, emissions boosts and margin discounts
/// within their maxima that never fall with the tier either.
/// Error cases:
/// - more than `MAX_VOLUME_TIERS` tiers
/// - a first tier with a threshold or a day divisor that needs anything
/// - thresholds not strictly ascending, or one above `Fixed::MAX_INPUT`
/// - a day divisor outside 1..=30, past which the window could never reach the tier
/// - a share outside 1..=100000 bps, or one below the share of the tier before it
/// - a margin floor outside 0..=10000 bps, or one above the floor of the tier before it
/// - a resting-order limit or request rate named for some tiers and not others, above its maximum, or
///   below that of the tier before it
/// - a fee discount, financing discount or emissions boost above its maximum, or below that of the tier
///   before it
/// - a margin discount above its maximum, tier 0's above zero, or one below that of the tier before it
pub fn validate_volume_tiers(tiers: &[VolumeTier]) -> Result<(), String> {
    if tiers.len() > MAX_VOLUME_TIERS {
        return Err(format!("volume_tiers has more than {MAX_VOLUME_TIERS} tiers"));
    }
    if tiers.first().is_some_and(|tier| !tier.threshold.is_zero() || tier.day_divisor != 1) {
        return Err("volume tier 0 needs a threshold of 0 and a day_divisor of 1".into());
    }
    if tiers.iter().any(|tier| tier.threshold > Fixed::MAX_INPUT)
        || tiers.windows(2).any(|pair| pair[0].threshold >= pair[1].threshold)
    {
        return Err(format!("volume tier thresholds must be strictly ascending, up to {}", Fixed::MAX_INPUT));
    }
    if tiers.iter().any(|tier| !(1..=WINDOW_DAYS as i64).contains(&tier.day_divisor)) {
        return Err(format!("a volume tier's day_divisor must be in 1..={WINDOW_DAYS}"));
    }
    if tiers.iter().any(|tier| !(1..=MAX_SHARE_BPS).contains(&tier.best_price_share_bps))
        || tiers.windows(2).any(|pair| pair[0].best_price_share_bps > pair[1].best_price_share_bps)
    {
        return Err(format!("best_price_share_bps must be in 1..={MAX_SHARE_BPS} and never fall with the tier"));
    }
    if tiers.iter().any(|tier| !(0..=MAX_MARGIN_FLOOR_BPS).contains(&tier.margin_floor_bps))
        || tiers.windows(2).any(|pair| pair[0].margin_floor_bps < pair[1].margin_floor_bps)
    {
        return Err(format!("margin_floor_bps must be in 0..={MAX_MARGIN_FLOOR_BPS} and never rise with the tier"));
    }
    limits::validate_limits(tiers)?;
    leverage::validate_margin_discounts(tiers)?;
    benefits::validate_benefits(tiers)
}

/// The UTC day of sequenced time `ms` falls on, counted from the epoch.
pub fn day_of(ms: Millis) -> i64 {
    ms.div_euclid(DAY_MS)
}

/// A day's `volume` towards `tier`, times its day divisor so no cap is rounded: at most the threshold,
/// in raw units.
fn day_share(volume: Fixed, tier: &VolumeTier) -> i128 {
    volume.raw().saturating_mul(tier.day_divisor.into()).min(tier.threshold.raw())
}

/// The counted volume `window` holds towards `tier`, each day's at most the tier's day cap, times its
/// day divisor: exact, so a cap the divisor does not divide still sums to the threshold.
fn capped_times_divisor(window: &[Fixed; WINDOW_DAYS], tier: &VolumeTier) -> i128 {
    window.iter().fold(0i128, |sum, volume| sum.saturating_add(day_share(*volume, tier)))
}

/// Whether the counted volume in `window` reaches `tier`.
fn reaches(window: &[Fixed; WINDOW_DAYS], tier: &VolumeTier) -> bool {
    // A validated threshold is at most `Fixed::MAX_INPUT` and a divisor at most 30, so this fits.
    capped_times_divisor(window, tier) >= tier.threshold.raw() * i128::from(tier.day_divisor)
}

/// The highest tier of `tiers` whose capped volume in `window` reaches its threshold.
fn tier_of(window: &[Fixed; WINDOW_DAYS], tiers: &[VolumeTier]) -> usize {
    tiers.iter().rposition(|tier| reaches(window, tier)).unwrap_or(0)
}

impl Engine {
    /// The tier table in force: from `V59`, the parameters'; `None` before it.
    pub(crate) fn volume_tiers_in_force(&self) -> Option<&[VolumeTier]> {
        let tiers = &self.params.as_ref()?.volume_tiers;
        (self.protocol_version >= ProtocolVersion::V59 && !tiers.is_empty()).then_some(tiers.as_slice())
    }

    /// The volume tier `account` trades at now: from `V59`, the highest its counted volume reaches, from `V98`
    /// with its standing family's (`standing_window`), and 0 before it.
    pub fn volume_tier(&self, account: AccountId) -> usize {
        self.volume_tier_at(account, self.hold_clock_time())
    }

    /// The volume tier `account` trades at at sequenced time `at`, from the books as last changed
    /// (`standing_window`): a lot whose time came by `at` counts and a day before `at`'s window does not. For
    /// a boundary a command catches up: from `V69` a fill of the account earlier in the catch-up has settled
    /// the book to the command's stamp, and the lots that settlement counted after `at` are left out.
    pub(crate) fn volume_tier_at(&self, account: AccountId, at: Millis) -> usize {
        let Some(tiers) = self.volume_tiers_in_force() else { return 0 };
        tier_of(&self.standing_window(account, at), tiers)
    }

    /// The volume counted toward `account`'s tier on each day of the window that ends on `at`'s day: its book's
    /// (`AccountVolume::window`), from `V98` with those of every account in its standing family added day by
    /// day (`Engine::standing_family`), each less the lots a catch-up counted early (`without_early`).
    pub(crate) fn standing_window(&self, account: AccountId, at: Millis) -> [Fixed; WINDOW_DAYS] {
        let mut window = [Fixed::ZERO; WINDOW_DAYS];
        for volume in self.standing_family(account).filter_map(|member| self.volumes.get(&member)) {
            let mut own = volume.window(at);
            // From `V69` a settlement in this catch-up may have counted lots whose time was after `at`.
            AccountVolume::without_early(&mut own, at, &volume.early);
            window.iter_mut().zip(own).for_each(|(day, counted)| *day = book::plus(*day, counted));
        }
        window
    }

    /// `account`'s volume book, as last changed: a lot whose time has come counts on its day when the
    /// book is next changed, and every read before then counts it (`volume_standing`).
    pub fn account_volume(&self, account: AccountId) -> Option<&AccountVolume> {
        self.volumes.get(&account)
    }

    /// The tier of the table in force `account` trades at now, from `V59`; `None` before it.
    pub(crate) fn tier_in_force(&self, account: AccountId) -> Option<&VolumeTier> {
        self.tier_in_force_at(account, self.hold_clock_time())
    }

    /// The tier of the table in force `account` trades at at `at` (`volume_tier_at`), from `V59`.
    pub(crate) fn tier_in_force_at(&self, account: AccountId, at: Millis) -> Option<&VolumeTier> {
        // The tier is below the table's length, which `volume_tiers_in_force` keeps above zero.
        self.volume_tiers_in_force().map(|table| &table[self.volume_tier_at(account, at)])
    }

    /// The share of each market's first bound `account`'s first band ends at now, in bps: from `V59`
    /// its tier's, and `None` before it, when every band is as listed.
    pub(crate) fn best_price_share(&self, account: AccountId) -> Option<i64> {
        self.tier_in_force(account).map(|tier| tier.best_price_share_bps)
    }

    /// `account`'s volume, tier, progress towards each tier and best-price bound in each market, from
    /// `V59`, from `V98` counting every book of its standing family (`Engine::standing_family`); `None` before
    /// `V59`.
    pub fn volume_standing(&self, account: AccountId) -> Option<VolumeStanding> {
        let tiers = self.volume_tiers_in_force()?;
        let now = self.hold_clock_time();
        let (mut window, mut pending) = ([Fixed::ZERO; WINDOW_DAYS], Fixed::ZERO);
        for volume in self.standing_family(account).filter_map(|member| self.volumes.get(&member)) {
            window.iter_mut().zip(volume.window(now)).for_each(|(day, counted)| *day = book::plus(*day, counted));
            pending = book::plus(pending, volume.pending(now));
        }
        let tier = tier_of(&window, tiers);
        let progress = tiers
            .iter()
            .map(|level| {
                let at_cap = |day: &&Fixed| day.is_positive() && day_share(**day, level) == level.threshold.raw();
                let capped = Fixed::from_raw(capped_times_divisor(&window, level) / i128::from(level.day_divisor));
                TierProgress { capped, days: window.iter().filter(at_cap).count() }
            })
            .collect();
        let share = tiers[tier].best_price_share_bps;
        let (max_resting_orders, requests_per_second) = self.tier_limits(tier);
        let (fee_discount_bps, financing_discount_bps, emissions_boost_bps) = self.tier_benefits(tier);
        let best_price_bounds = self
            .markets
            .iter()
            .filter_map(|(id, market)| {
                AccountBands::new(market.spec.spread_tiers(), share).best_price_bound().map(|bound| (*id, bound))
            })
            .collect();
        Some(VolumeStanding {
            tier,
            matured: window.iter().copied().sum(),
            pending,
            progress,
            best_price_bounds,
            max_resting_orders,
            requests_per_second,
            fee_discount_bps,
            financing_discount_bps,
            emissions_boost_bps,
            margin_discount_bps: (self.protocol_version >= ProtocolVersion::V106)
                .then(|| self.tier_margin_of(Some(&tiers[tier])).discount_bps),
        })
    }
}

#[cfg(test)]
mod tests;
