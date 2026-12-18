//! Market listings. Every field here is protocol: listings enter the engine as sequenced admin
//! commands, so the public log records exactly which rules applied to every fill.

use std::iter::once;

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::fixed::Rounding;
use crate::futures::{FuturesContract, validate_contracts};
use crate::guaranteed_stop::GuaranteedStopSpec;
use crate::knock_out::KnockOutSpec;
use crate::session::Schedule;
use crate::spread_tier::{SpreadTier, spread_floor_tenth_bps, validate_spread_tiers};
use crate::toxicity::MARKOUT_FLOOR_BPS;
use crate::types::{AssetClass, MarketId};
use crate::volume_tier::TierMargin;

/// The most markets that are not binary strikes the engine lists, knock-outs and option series included.
pub const MAX_LISTED_MARKETS: usize = 256;
/// The most any per-trade rate may be: 100%.
const MAX_RATE_BPS: i64 = 10_000;
/// The most a house exposure cap may be: ten times house NAV.
const MAX_HOUSE_CAP_BPS: i64 = 100_000;
/// The FX pairs the engine converts at, by symbol.
const EUR_USD: &str = "EUR-USD";
const GBP_USD: &str = "GBP-USD";
const USD_JPY: &str = "USD-JPY";
/// The most one unit of a quote currency may be worth: 10 USD, above any real currency's value. It
/// bounds how far a conversion scales an amount up; an FX index past it converts nothing.
const MAX_USD_PER_UNIT: Fixed = Fixed::from_int(10);

/// A market listing. Prices are in the quote currency. Every notional bound here is USD, and so is
/// every amount the market moves for an account or the house: PnL and financing accrue in the quote
/// currency and convert at the FX index, rounding toward the house. What a trader is credited or
/// may use rounds down; what a trader is charged, and the exposure and limits that guard the house,
/// round up.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarketSpec {
    pub id: MarketId,
    pub symbol: String,
    pub asset_class: AssetClass,
    /// USD unless declared. Left out of the encoding while USD, so USD listings keep their roots.
    #[serde(default, skip_serializing_if = "QuoteCurrency::is_usd")]
    pub quote_currency: QuoteCurrency,
    pub schedule: Schedule,
    /// Margin bands by position notional (USD): each band's rate applies to the slice of notional
    /// inside it.
    pub margin_tiers: Vec<Tier>,
    /// Size spread bands by position notional (USD). Before `V52` the spread is charged only on the
    /// slice of a trade that grows the account's absolute position notional through each band; from
    /// `V52` on the slice it closes too, through the same bands, so splitting a large order doesn't
    /// avoid it and a round trip pays it twice.
    pub spread_tiers: Vec<SpreadTier>,
    pub price_rules: PriceRules,
    /// Largest adverse move from the price the client saw that a market order will still fill at.
    /// Beyond this the order is declined.
    pub max_slippage_bps: i64,
    pub financing: FinancingSpec,
    /// Cap on the house's net notional in this market, in bps of house NAV.
    pub house_cap_bps: i64,
    /// Smallest notional (USD) of an order that adds risk, measured on the whole order.
    #[serde(default)]
    pub min_order_notional: Fixed,
    /// From protocol `V6`, the least the market cap may be, in USD notional, however small or
    /// negative house NAV is. Zero means none, and is left out of the encoding.
    #[serde(default, skip_serializing_if = "Fixed::is_zero")]
    pub house_cap_floor: Fixed,
    /// From protocol `V21`, the futures contracts the market prices from, in roll order, with its
    /// index roll-adjusted across them (`futures`). Empty for a market priced from spot quotes, and
    /// left out of the encoding then.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contracts: Vec<FuturesContract>,
    /// From protocol `V54`, the least the market's markout spread may be, in bps of the index: the
    /// toxicity score's unit (`toxicity`). Set at listing and fixed after; left out of the encoding
    /// while unset, as it is before `V54`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markout_floor_bps: Option<Fixed>,
    /// From protocol `V60`, the least rate each margin band charges over the market's weekend gap
    /// (`weekend`), in bps; zero for none, and left out of the encoding then.
    #[serde(default, skip_serializing_if = "is_zero_bps")]
    pub weekend_margin_bps: i64,
    /// From protocol `V79`, how far beyond its reference price a take profit or stop loss must lie, in
    /// bps (`levels`). Left out of the encoding while unset, as it is before `V79`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_level_distance_bps: Option<i64>,
    /// From protocol `V97`, what the market offers guaranteed stops at (`guaranteed_stop`). Left out of the
    /// encoding while unset, as it is before `V97`: the market offers none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guaranteed_stop: Option<GuaranteedStopSpec>,
    /// From protocol `V103`, the underlying a knock-out market follows and the way it goes (`knock_out`). Left out of
    /// the encoding while unset, as it is before `V103`: the market is not a knock-out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knock_out: Option<KnockOutSpec>,
    /// From protocol `V104`, what makes the market an option series (`options`): its mark is derived, and
    /// it is never open. Left out of the encoding for any other market.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option: Option<crate::options::OptionSpec>,
    /// From protocol `V107`, what makes the market a binary (`binary`): its mark is the yes price, derived, and it
    /// is never open to CFD trading. Left out of the encoding for any other market.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<crate::binary::BinarySpec>,
}

/// The currency a market's prices are quoted in. Any other than USD names the FX market whose index
/// converts it to USD: the listed market for its pair. USD-JPY may name itself, for its own yen PnL.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "currency", rename_all = "snake_case", deny_unknown_fields)]
pub enum QuoteCurrency {
    #[default]
    Usd,
    /// Converted at a EUR-USD index: USD per euro.
    Eur { fx_market: MarketId },
    /// Converted at a GBP-USD index: USD per pound.
    Gbp { fx_market: MarketId },
    /// Converted at a USD-JPY index: yen per USD.
    Jpy { fx_market: MarketId },
}

/// A band in a tier table. `up_to: None` means unbounded and must be last.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tier {
    #[serde(default)]
    pub up_to: Option<Fixed>,
    pub bps: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriceRules {
    /// A source quote older than this (relative to the sequenced time) is ignored.
    pub max_age_ms: i64,
    /// If fresh sources disagree by more than this the market has no price.
    pub max_divergence_bps: i64,
    pub min_sources: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinancingSpec {
    /// Key into the benchmark rate table, e.g. "SOFR", "SONIA", "ESTR".
    pub benchmark: String,
    /// Annual markup over the benchmark: longs pay benchmark + markup, shorts receive
    /// benchmark - markup (and pay if that is negative).
    pub markup_bps: i64,
    /// 360 or 365.
    pub day_basis: i64,
}

impl PriceRules {
    /// Whether any rule is looser than `other`'s: fewer sources, a longer freshness bound or a wider
    /// divergence bound.
    pub fn looser_than(&self, other: &PriceRules) -> bool {
        self.min_sources < other.min_sources
            || self.max_age_ms > other.max_age_ms
            || self.max_divergence_bps > other.max_divergence_bps
    }
}

impl MarketSpec {
    /// Whether the market's mark is derived, not quoted by a venue: an option series or a binary. Such a market is
    /// never open to CFD trading, takes no venue quote, corporate action or listing-time ceiling, and is
    /// exempt from every check that reads a market's session or its venue prices.
    pub fn derived_mark(&self) -> bool {
        self.option.is_some() || self.binary.is_some()
    }

    /// Whether the market is of none of the kinds a listing may name: no option series, knock-out or binary. Only
    /// such a market underlies any of them.
    pub fn is_plain(&self) -> bool {
        !self.derived_mark() && self.knock_out.is_none()
    }

    /// Checks the listing is internally consistent and every rate is in range.
    /// Error cases:
    /// - an empty symbol, or a schedule that can never open
    /// - a tier table that is empty, out of order, or not unbounded at the end
    /// - a margin rate outside 1..=10000 bps, or a spread rate outside 0..=10000 bps, or outside
    ///   0..=100000 tenths of a bp for a band written in tenths
    /// - `min_sources` of zero, a non-positive `max_age_ms`, or a divergence outside 0..=10000 bps
    /// - a slippage bound outside 0..=10000 bps, or a house cap outside 1..=100000 bps
    /// - a financing markup outside ±10000 bps, or a day basis other than 360 or 365
    /// - a minimum order notional or a house cap floor below zero or above `Fixed::MAX_INPUT`
    /// - futures contracts that are unnamed, named twice, or out of roll order
    /// - a markout floor outside `toxicity::MARKOUT_FLOOR_BPS`
    /// - a weekend margin outside 0..=10000 bps, or other than zero on a market that is always open
    /// - a minimum level distance outside 1..=10000 bps
    /// - a guaranteed-stop spec `GuaranteedStopSpec::validate` refuses
    /// - an option part `OptionSpec::validate` refuses, or a binary part `BinarySpec::validate` refuses
    /// - an option series or binary that is also a knock-out market, or names a guaranteed-stop spec, or a market
    ///   that is both an option series and a binary
    pub fn validate(&self) -> Result<(), String> {
        if self.symbol.is_empty() {
            return Err("symbol is empty".into());
        }
        self.schedule.validate()?;
        validate_tiers("margin_tiers", &self.margin_tiers, 1)?;
        validate_spread_tiers("spread_tiers", &self.spread_tiers)?;
        let rules = &self.price_rules;
        if rules.min_sources == 0 || rules.max_age_ms <= 0 {
            return Err("price_rules needs min_sources >= 1 and max_age_ms > 0".into());
        }
        if !(0..=MAX_RATE_BPS).contains(&rules.max_divergence_bps)
            || !(0..=MAX_RATE_BPS).contains(&self.max_slippage_bps)
        {
            return Err("max_divergence_bps and max_slippage_bps must be in 0..=10000".into());
        }
        if !(1..=MAX_HOUSE_CAP_BPS).contains(&self.house_cap_bps) {
            return Err("house_cap_bps must be in 1..=100000".into());
        }
        if !(-MAX_RATE_BPS..=MAX_RATE_BPS).contains(&self.financing.markup_bps) {
            return Err("financing.markup_bps must be within ±10000".into());
        }
        if !matches!(self.financing.day_basis, 360 | 365) {
            return Err("financing.day_basis must be 360 or 365".into());
        }
        if self.min_order_notional.is_negative() || self.min_order_notional > Fixed::MAX_INPUT {
            return Err("min_order_notional out of range".into());
        }
        if self.house_cap_floor.is_negative() || self.house_cap_floor > Fixed::MAX_INPUT {
            return Err("house_cap_floor out of range".into());
        }
        if self.markout_floor_bps.is_some_and(|floor| !MARKOUT_FLOOR_BPS.contains(&floor)) {
            return Err(format!("markout_floor_bps must be in {MARKOUT_FLOOR_BPS:?}"));
        }
        if !(0..=MAX_RATE_BPS).contains(&self.weekend_margin_bps) {
            return Err("weekend_margin_bps must be in 0..=10000".into());
        }
        if let Some(option) = &self.option {
            option.validate()?;
        }
        if let Some(binary) = &self.binary {
            binary.validate()?;
        }
        if self.option.is_some() && (self.knock_out.is_some() || self.guaranteed_stop.is_some()) {
            return Err("an option series is neither a knock-out market nor one that offers guaranteed stops".into());
        }
        if self.binary.is_some() && (self.knock_out.is_some() || self.guaranteed_stop.is_some()) {
            return Err("a binary is neither a knock-out market nor one that offers guaranteed stops".into());
        }
        if self.option.is_some() && self.binary.is_some() {
            return Err("a market is not both an option series and a binary".into());
        }
        if self.weekend_margin_bps != 0 && self.schedule == Schedule::AlwaysOpen {
            return Err("weekend_margin_bps needs a weekly schedule".into());
        }
        if self.min_level_distance_bps.is_some_and(|bps| !(1..=MAX_RATE_BPS).contains(&bps)) {
            return Err("min_level_distance_bps must be in 1..=10000".into());
        }
        if let Some(spec) = &self.guaranteed_stop {
            spec.validate()?;
        }
        validate_contracts(&self.contracts)
    }

    /// Writes every spread band in tenths of a bp, each raised to its class's floor: how `V52`'s
    /// activation converts a listing, and the form a config under `V52` gives an earlier one.
    pub fn convert_spread_tiers(&mut self) {
        let floor = spread_floor_tenth_bps(self.asset_class);
        self.spread_tiers = self.spread_tiers.iter().map(|tier| tier.converted(floor)).collect();
    }

    /// Margin required for a position of `notional` (either sign), each band's charge rounded as
    /// `rounding` says.
    pub fn margin_for(&self, notional: Fixed, rounding: Rounding) -> Fixed {
        staircase(&self.margin_tiers, Fixed::ZERO, notional.abs(), rounding)
    }

    /// Margin required for a position of `notional` (either sign) over the market's weekend gap:
    /// each band charges at least the weekend margin rate, each band's charge rounded as `rounding`
    /// says. With no weekend margin, the margin `margin_for` gives.
    pub fn weekend_margin_for(&self, notional: Fixed, rounding: Rounding) -> Fixed {
        self.floored_margin_for(notional, TierMargin::floor(self.weekend_margin_bps), rounding)
    }

    /// The margin a volume tier's `margin` sets on this market's bands: none, floor or discount, on a knock-out
    /// market, whose position holds its maximum loss and premium instead, but for the weekend rate a band rises to.
    pub fn tier_margin_for(&self, margin: TierMargin) -> TierMargin {
        if self.knock_out.is_some() {
            TierMargin { weekend_bps: margin.weekend_bps, ..TierMargin::NONE }
        } else {
            margin
        }
    }

    /// Margin required for a position of `notional` (either sign) with each band charging the rate `margin` sets
    /// (`TierMargin::rate`), each band's charge rounded as `rounding` says. With no floor and no discount, the
    /// margin `margin_for` gives.
    pub fn floored_margin_for(&self, notional: Fixed, margin: TierMargin, rounding: Rounding) -> Fixed {
        floored_margin(&self.margin_tiers, notional, margin, rounding)
    }

    /// The most leverage a position in the market can take or approach with each margin band charged as
    /// `margin` charges it, rounded down: a position's notional over its margin, rounded as a
    /// requirement is, peaks where the average rate up to its notional is lowest, at a band's end or,
    /// past the last band's start, at that band's rate as the notional grows. It reads the band ends
    /// and the last band's limit alone, so for a band end finer than the requirement's resolution
    /// ($0.00001) a position's own rounding can differ from it by up to one step of that resolution.
    pub fn max_leverage(&self, margin: TierMargin) -> Fixed {
        // A validated listing has at least one band, the last unbounded, each at 1 bps or more, and
        // positive band ends, so no margin here is zero; a discount never takes a band below 1 bp.
        let last = margin.rate(self.margin_tiers.last().expect("a listing has a margin band").bps);
        let limit = Fixed::from_int(10_000).div_rounded(Fixed::from_int(last), Rounding::Down);
        let ends = self
            .margin_tiers
            .iter()
            .filter_map(|tier| tier.up_to)
            .map(|end| end.div_rounded(self.floored_margin_for(end, margin, Rounding::Up), Rounding::Down));
        ends.fold(limit, Fixed::max)
    }

    /// Checks this listing's quote currency against the FX pairs, given the symbol of each market
    /// already listed. A pair's own listing (EUR-USD, GBP-USD, or USD-JPY, by symbol) is quoted in its
    /// second currency: USD, or yen at its own index for USD-JPY. Any other listing quoted outside USD
    /// converts at the listed market for its pair.
    /// Error cases:
    /// - a pair's listing quoted in a currency other than the pair's second
    /// - a quote currency other than USD whose FX market is not the listed market for its pair
    pub fn check_fx_market<'m>(&'m self, listed_symbol: impl Fn(MarketId) -> Option<&'m str>) -> Result<(), String> {
        let own = match self.symbol.as_str() {
            EUR_USD | GBP_USD => Some(QuoteCurrency::Usd),
            USD_JPY => Some(QuoteCurrency::Jpy { fx_market: self.id }),
            _ => None,
        };
        if let Some(own) = own
            && own != self.quote_currency
        {
            return Err(format!("{} must be quoted as {own:?}", self.symbol));
        }
        let (Some(fx_market), Some(pair)) = (self.quote_currency.fx_market(), self.quote_currency.pair()) else {
            return Ok(());
        };
        let symbol = if fx_market == self.id { Some(self.symbol.as_str()) } else { listed_symbol(fx_market) };
        let is_pair = symbol == Some(pair);
        if !is_pair {
            return Err(format!("fx_market {fx_market} is not the listed {pair} market"));
        }
        Ok(())
    }
}

impl QuoteCurrency {
    /// True for USD, which needs no conversion.
    pub fn is_usd(&self) -> bool {
        *self == QuoteCurrency::Usd
    }

    /// The symbol of the FX market whose index converts this currency, or `None` for USD.
    fn pair(self) -> Option<&'static str> {
        match self {
            QuoteCurrency::Usd => None,
            QuoteCurrency::Eur { .. } => Some(EUR_USD),
            QuoteCurrency::Gbp { .. } => Some(GBP_USD),
            QuoteCurrency::Jpy { .. } => Some(USD_JPY),
        }
    }

    /// The market whose index converts this currency to USD, or `None` for USD.
    pub fn fx_market(self) -> Option<MarketId> {
        match self {
            QuoteCurrency::Usd => None,
            QuoteCurrency::Eur { fx_market } | QuoteCurrency::Gbp { fx_market } | QuoteCurrency::Jpy { fx_market } => {
                Some(fx_market)
            }
        }
    }

    /// `amount` in this currency, in USD at `fx`, its FX market's index: times a EUR-USD or GBP-USD
    /// index, over a USD-JPY one, rounded as `rounding` says. A USD amount is returned as it is.
    /// Panics on a non-zero amount in another currency with no index, which callers rule out.
    pub fn to_usd(self, amount: Fixed, fx: Option<Fixed>, rounding: Rounding) -> Fixed {
        match (self, fx) {
            (QuoteCurrency::Usd, _) => amount,
            (QuoteCurrency::Eur { .. } | QuoteCurrency::Gbp { .. }, Some(fx)) => amount.mul_rounded(fx, rounding),
            (QuoteCurrency::Jpy { .. }, Some(fx)) => amount.div_rounded(fx, rounding),
            (_, None) => {
                assert!(amount.is_zero(), "{amount} in {self:?} has no FX index to convert at");
                amount
            }
        }
    }

    /// `to_usd`, with `None` where it panics or overflows: a non-zero amount with no index, or a zero
    /// yen index.
    pub(crate) fn checked_to_usd(self, amount: Fixed, fx: Option<Fixed>, rounding: Rounding) -> Option<Fixed> {
        match (self, fx) {
            (QuoteCurrency::Usd, _) => Some(amount),
            (QuoteCurrency::Eur { .. } | QuoteCurrency::Gbp { .. }, Some(fx)) => {
                amount.checked_mul_div(fx, Fixed::ONE, rounding)
            }
            (QuoteCurrency::Jpy { .. }, Some(fx)) => amount.checked_mul_div(Fixed::ONE, fx, rounding),
            (_, None) => amount.is_zero().then_some(amount),
        }
    }

    /// `amount` in USD, in this currency at `fx`: the inverse of [`QuoteCurrency::to_usd`], rounded
    /// as `rounding` says.
    /// Panics on a non-zero amount in another currency with no index, which callers rule out.
    pub fn from_usd(self, amount: Fixed, fx: Option<Fixed>, rounding: Rounding) -> Fixed {
        match (self, fx) {
            (QuoteCurrency::Usd, _) => amount,
            (QuoteCurrency::Eur { .. } | QuoteCurrency::Gbp { .. }, Some(fx)) => amount.div_rounded(fx, rounding),
            (QuoteCurrency::Jpy { .. }, Some(fx)) => amount.mul_rounded(fx, rounding),
            (_, None) => {
                assert!(amount.is_zero(), "{amount} USD has no FX index to convert to {self:?} at");
                amount
            }
        }
    }

    /// Whether `fx`, a valid index of this currency's FX market, can convert it: one unit of the
    /// currency is worth at most `MAX_USD_PER_UNIT`.
    pub fn converts_at(self, fx: Fixed) -> bool {
        self.to_usd(Fixed::ONE, Some(fx), Rounding::Up) <= MAX_USD_PER_UNIT
    }
}

/// Whether a rate in bps is zero, so the encoding leaves it out.
pub(crate) fn is_zero_bps(bps: &i64) -> bool {
    *bps == 0
}

/// Checks a tier table: non-empty, strictly increasing bounds, unbounded last band, and every rate
/// in `min_bps..=10000`.
/// Error cases:
/// - an empty table
/// - a bounded last band, or an unbounded band before the last
/// - a bound that does not exceed the previous one
/// - a rate outside `min_bps..=10000`
pub(crate) fn validate_tiers(name: &str, tiers: &[Tier], min_bps: i64) -> Result<(), String> {
    validate_bounds(name, &tiers.iter().map(|t| t.up_to).collect::<Vec<_>>())?;
    if tiers.iter().any(|t| !(min_bps..=MAX_RATE_BPS).contains(&t.bps)) {
        return Err(format!("{name}: rates must be in {min_bps}..=10000 bps"));
    }
    Ok(())
}

/// Checks a band table's upper bounds: at least one band, positive and strictly increasing bounds,
/// and only the last band unbounded.
/// Error cases:
/// - an empty table
/// - a bounded last band, or an unbounded band before the last
/// - a bound that does not exceed the previous one
pub(crate) fn validate_bounds(name: &str, up_tos: &[Option<Fixed>]) -> Result<(), String> {
    let Some((last, bounded)) = up_tos.split_last() else {
        return Err(format!("{name} is empty"));
    };
    if last.is_some() {
        return Err(format!("{name}: last tier must be unbounded"));
    }
    let bounds: Vec<Fixed> = bounded
        .iter()
        .map(|up_to| up_to.ok_or_else(|| format!("{name}: only the last tier may be unbounded")))
        .collect::<Result<_, _>>()?;
    if bounds.first().is_some_and(|b| !b.is_positive()) || bounds.windows(2).any(|w| w[1] <= w[0]) {
        return Err(format!("{name}: bands must be positive and strictly increasing"));
    }
    Ok(())
}

/// Margin required for a position of `notional` (either sign) under margin bands `tiers`, each band
/// charging the rate `margin` sets, each band's charge rounded as `rounding` says.
pub(crate) fn floored_margin(tiers: &[Tier], notional: Fixed, margin: TierMargin, rounding: Rounding) -> Fixed {
    let bands = tiers.iter().map(|tier| (tier.up_to, margin.rate(tier.bps)));
    banded(bands, Fixed::ZERO, notional.abs(), |slice, bps| slice.mul_bps_rounded(bps, rounding))
}

/// Cost of moving from notional `from` to `to` (`from <= to`) through banded rates: each band's bps
/// applies to the slice of `[from, to]` inside it, and each band's charge rounds as `rounding` says.
pub fn staircase(tiers: &[Tier], from: Fixed, to: Fixed, rounding: Rounding) -> Fixed {
    banded(tiers.iter().map(|t| (t.up_to, t.bps)), from, to, |slice, bps| slice.mul_bps_rounded(bps, rounding))
}

/// Cost of moving from notional `from` to `to` through `bands`, each an upper bound and a rate:
/// `charge` prices the slice of `[from, to]` inside each band at its rate.
pub(crate) fn banded(
    bands: impl Iterator<Item = (Option<Fixed>, i64)> + Clone,
    from: Fixed,
    to: Fixed,
    charge: impl Fn(Fixed, i64) -> Fixed,
) -> Fixed {
    if to <= from {
        return Fixed::ZERO;
    }
    let lows = once(Fixed::ZERO).chain(bands.clone().filter_map(|(up_to, _)| up_to));
    bands
        .zip(lows)
        .map(|((up_to, rate), lo)| {
            let start = from.max(lo);
            let end = up_to.map_or(to, |hi| to.min(hi));
            if end > start { charge(end - start, rate) } else { Fixed::ZERO }
        })
        .sum()
}

#[cfg(test)]
mod tests;
