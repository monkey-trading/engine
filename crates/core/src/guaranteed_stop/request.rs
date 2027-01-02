//! Setting a guaranteed stop: what an order or a levels request may flag, and what it is checked against.

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::account::Position;
use crate::command::{OrderKind, OrderRequest};
use crate::engine::Engine;
use crate::event::Reject;
use crate::execution::{Exec, Priced};
use crate::fixed::Rounding;
use crate::fixed::SCALE;
use crate::guaranteed_stop::{GuaranteedStopSpec, MAX_PREMIUM_TENTH_BPS};
use crate::levels::PositionLevels;
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId};

/// The stop loss an order names, and whether it guarantees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NamedStop {
    pub(crate) level: Fixed,
    pub(crate) guaranteed: bool,
}

impl OrderRequest {
    /// The stop the order names, with whether it is guaranteed. A trail replaces the stop the position holds
    /// as an ordinary stop does, so it names one that is not guaranteed, at no level.
    pub(crate) fn named_stop(&self) -> Option<NamedStop> {
        match (self.stop_loss, self.trail_bps) {
            (Some(level), None) => Some(NamedStop { level, guaranteed: self.guaranteed_stop }),
            (_, Some(_)) => Some(NamedStop { level: Fixed::ZERO, guaranteed: false }),
            (None, None) => None,
        }
    }
}

/// Checks a request does not name a trail guaranteed, before it is authorised: no struct signs the pair, so a
/// signature over either half would stand for it, and the refusal must not use a nonce.
/// Error cases:
/// - `guaranteed` with a trail named
pub(crate) fn check_no_guaranteed_trail(guaranteed: bool, trail_bps: Option<i64>) -> Result<(), Reject> {
    if guaranteed && trail_bps.is_some() {
        Err(unavailable("a guaranteed stop needs a stop loss and no trail"))
    } else {
        Ok(())
    }
}

/// The refusal of a guaranteed stop the rules do not offer, for `reason`.
fn unavailable(reason: &str) -> Reject {
    Reject::GuaranteedStopUnavailable { reason: reason.into() }
}

/// Whether `levels` moves `held`'s guaranteed stop to a level further from the closing price of a position that
/// is long when `long`, keeping it guaranteed.
pub(crate) fn moves_further(held: PositionLevels, levels: PositionLevels, long: bool) -> bool {
    match (held.guaranteed.then_some(held.stop_loss).flatten(), levels.guaranteed.then_some(levels.stop_loss).flatten())
    {
        (Some(held), Some(level)) => {
            if long {
                level < held
            } else {
                level > held
            }
        }
        _ => false,
    }
}

impl Engine {
    /// `market`'s guaranteed-stop spec.
    /// Error cases:
    /// - before `V97`, or a market whose listing names no spec
    fn guaranteed_spec(&self, market: MarketId) -> Result<GuaranteedStopSpec, Reject> {
        if self.protocol_version < ProtocolVersion::V97 {
            return Err(unavailable("guaranteed stops need a later protocol version"));
        }
        self.markets
            .get(&market)
            .ok_or(Reject::UnknownMarket)?
            .spec
            .guaranteed_stop()
            .ok_or_else(|| unavailable("the market offers no guaranteed stops"))
    }

    /// How far from its closing price a guaranteed stop in `market` must lie now, in bps of that price: the
    /// spec's distance, or its multiple at the market's stress level where that is larger. The multiple is the
    /// spec's stress multiple from `V102`, where it names one, else the stress table's size-spread multiple.
    pub(crate) fn guaranteed_min_distance_bps(&self, market: MarketId, spec: GuaranteedStopSpec) -> i64 {
        widened(spec.min_distance_bps, self.guaranteed_stress_multiple_bps(market, spec))
    }

    /// The multiple, in bps of one, that `market`'s stress level widens its guaranteed-stop distances by: the
    /// spec's stress multiple from `V102`, where it names one, else the stress table's size-spread multiple.
    fn guaranteed_stress_multiple_bps(&self, market: MarketId, spec: GuaranteedStopSpec) -> i64 {
        let params = self.params.as_ref().expect("callers check params are set");
        let level = self.markets[&market].stress.level;
        match spec.stress_multiples.filter(|_| self.protocol_version >= ProtocolVersion::V102) {
            Some(multiples) => multiples.at(level),
            None => params.stress_levels[level].size_spread_multiplier_bps.max(0),
        }
    }

    /// How far from its closing price a guaranteed stop in `market` may lie now, in bps of that price, from
    /// `V102`, where the spec names a maximum distance: that distance widened by the stress level as the minimum
    /// distance is, so a stop stays offered under stress.
    pub(crate) fn guaranteed_max_distance_bps(&self, market: MarketId, spec: GuaranteedStopSpec) -> Option<i64> {
        let max = spec.max_distance_bps.filter(|_| self.protocol_version >= ProtocolVersion::V102)?;
        Some(widened(max, self.guaranteed_stress_multiple_bps(market, spec)))
    }

    /// The premium rate, in tenths of a bp, of a guaranteed stop at `level` set now against `reference`, the
    /// closing price of a position that is long when `long`: the spec's rate, and from `V102`, where the spec
    /// names a premium slope, that much more for each bp of distance beyond the minimum distance at the market's
    /// stress level, rounded up and at most `MAX_PREMIUM_TENTH_BPS`. `None` where the spec's rate applies as it is.
    pub(crate) fn guaranteed_rate_tenth_bps(
        &self,
        market: MarketId,
        spec: GuaranteedStopSpec,
        long: bool,
        level: Fixed,
        reference: Fixed,
    ) -> Option<i64> {
        let slope = spec.premium_slope_milli.filter(|_| self.protocol_version >= ProtocolVersion::V102)?;
        let past = if long { reference - level } else { level - reference };
        let ratio = past.max(Fixed::ZERO).div_rounded(reference, Rounding::Up);
        let distance_bps = (ratio.raw() * 10_000 + SCALE - 1) / SCALE;
        let extra = (distance_bps - i128::from(self.guaranteed_min_distance_bps(market, spec))).max(0);
        let rate = i128::from(spec.premium_tenth_bps) + (i128::from(slope) * extra + 999) / 1_000;
        Some(i64::try_from(rate.min(i128::from(MAX_PREMIUM_TENTH_BPS))).unwrap_or(MAX_PREMIUM_TENTH_BPS))
    }

    /// Checks `level` lies at least `market`'s guaranteed-stop distance now beyond `reference`, the closing
    /// price of a position that is long when `long`, and from `V102` at most its maximum distance.
    /// Error cases:
    /// - a level short of that distance, or on the other side of `reference`, as `Reject::GuaranteedStopTooClose`
    /// - from `V102`, a level further than the spec's maximum distance, as `Reject::GuaranteedStopTooFar`
    pub(crate) fn check_guaranteed_distance(
        &self,
        market: MarketId,
        spec: GuaranteedStopSpec,
        long: bool,
        level: Fixed,
        reference: Fixed,
    ) -> Result<(), Reject> {
        let min_distance_bps = self.guaranteed_min_distance_bps(market, spec);
        let distance = reference.mul_bps_rounded(min_distance_bps, Rounding::Up);
        let far = if long { level <= reference - distance } else { level >= reference + distance };
        if !far {
            return Err(Reject::GuaranteedStopTooClose { level, min_distance_bps, reference });
        }
        self.check_guaranteed_max_distance(market, spec, long, level, reference)
    }

    /// Checks `level` lies at most the market's maximum distance now beyond `reference`, from `V102`, where the spec
    /// names one. The distance rounds up as the minimum distance does, so a market whose two are equal offers the
    /// stop at that distance.
    /// Error cases:
    /// - a level further than that, as `Reject::GuaranteedStopTooFar`
    pub(crate) fn check_guaranteed_max_distance(
        &self,
        market: MarketId,
        spec: GuaranteedStopSpec,
        long: bool,
        level: Fixed,
        reference: Fixed,
    ) -> Result<(), Reject> {
        let Some(max_distance_bps) = self.guaranteed_max_distance_bps(market, spec) else { return Ok(()) };
        let reach = reference.mul_bps_rounded(max_distance_bps, Rounding::Up);
        let within = if long { level >= reference - reach } else { level <= reference + reach };
        if within { Ok(()) } else { Err(Reject::GuaranteedStopTooFar { level, max_distance_bps, reference }) }
    }

    /// Checks a levels request may flag `levels`' stop loss guaranteed on `account`'s position `pos` in
    /// `market`, which holds `held`: nothing is checked of a stop that stays as it is, or is not guaranteed.
    /// While the market cannot trade only a guaranteed stop moved further away is accepted, and from `V102`, where
    /// the spec names a maximum distance, within it of the position's last mark: an open market with no price has
    /// no mark to measure from, so none moves. The cap and the margin are checked where the stop's notional or
    /// premium grows.
    /// Error cases:
    /// - a flag with no stop loss, or in a market with no spec, or before `V97`
    /// - the market shut or unpriced and the stop new or moved nearer
    /// - a level `Engine::check_guaranteed_distance` refuses, or while the market cannot trade, one beyond the
    ///   maximum distance of the position's last mark, or any with a maximum and no price or mark to measure from
    /// - a cap `Engine::check_guaranteed_caps` refuses
    /// - equity below the initial requirement with the larger premium held back
    pub(crate) fn check_guaranteed_levels(
        &self,
        account: AccountId,
        market: MarketId,
        pos: Position,
        held: PositionLevels,
        levels: PositionLevels,
    ) -> Result<(), Reject> {
        if !levels.guaranteed {
            return Ok(());
        }
        let Some(level) = levels.stop_loss.filter(|_| levels.trail.is_none()) else {
            return Err(unavailable("a guaranteed stop needs a stop loss and no trail"));
        };
        let spec = self.guaranteed_spec(market)?;
        if held.guaranteed && held.stop_loss == Some(level) {
            return Ok(());
        }
        let long = pos.qty.is_positive();
        match self.live_closing_price(account, market) {
            Some(reference) => self.check_guaranteed_distance(market, spec, long, level, reference)?,
            None => {
                if !moves_further(held, levels, long) {
                    return Err(unavailable("the market cannot trade: a guaranteed stop may only move further away"));
                }
                if self.guaranteed_max_distance_bps(market, spec).is_some() {
                    let reference = self.levels_reference(account, market).ok_or_else(|| {
                        unavailable("the market has no price to measure a guaranteed stop's maximum distance from")
                    })?;
                    self.check_guaranteed_max_distance(market, spec, long, level, reference)?;
                }
            }
        }
        let current = self.guaranteed_contribution(account, market);
        let delta = pos.qty.abs().mul_rounded(level, Rounding::Up) - current;
        // Moving a stop further away leaves the house's exposure to the gap where it was.
        if delta.is_positive() && !moves_further(held, levels, long) {
            self.check_guaranteed_caps(market, delta)?;
        }
        let acct = &self.accounts[&account];
        // The rate the stop would be set at, measured as the write measures it, from the closing price or last mark.
        let reference = self.levels_reference(account, market);
        let rate = reference.and_then(|reference| self.guaranteed_rate_tenth_bps(market, spec, long, level, reference));
        let grown = self.guaranteed_premium(market, pos.qty, level, rate)
            - held.stop_loss.filter(|_| held.guaranteed).map_or(Fixed::ZERO, |held_level| {
                self.guaranteed_premium(market, pos.qty, held_level, held.premium_tenth_bps)
            });
        if grown.is_positive() {
            let (equity, required) = self.equity_and_initial_margin_now(account, acct);
            if equity < required + grown {
                return Err(Reject::InsufficientMargin { equity, required: required + grown });
            }
        }
        Ok(())
    }

    /// The premium rate to record with `levels`, the levels `account`'s position in `market` is about to hold in
    /// place of `held`: from `V102` the rate of a guaranteed stop set or moved now, measured against the position's
    /// closing price or last mark, and that of the stop `held` already holds where it is unchanged. `None` for a
    /// stop that is not guaranteed, in a market naming no premium slope, or with no price or mark to measure from.
    pub(crate) fn recorded_premium_rate(
        &self,
        account: AccountId,
        market: MarketId,
        held: PositionLevels,
        levels: PositionLevels,
    ) -> Option<i64> {
        let level = levels.stop_loss.filter(|_| levels.guaranteed)?;
        if held.guaranteed && held.stop_loss == Some(level) {
            return held.premium_tenth_bps;
        }
        let spec = self.markets.get(&market)?.spec.guaranteed_stop()?;
        let long = self.accounts.get(&account)?.position(market).qty.is_positive();
        let reference = self.levels_reference(account, market)?;
        self.guaranteed_rate_tenth_bps(market, spec, long, level, reference)
    }

    /// The premium rate of the guaranteed stop at `level` that `exec`'s fill at `priced` leaves on `after`, the
    /// position it leaves: as `Engine::recorded_premium_rate` would record it, measured against the position's
    /// closing price at the fill's index. `None` where the spec's rate applies as it is.
    pub(crate) fn order_stop_rate(&self, exec: &Exec, priced: &Priced, after: Position, level: Fixed) -> Option<i64> {
        let market = &self.markets[&exec.market];
        let spec = market.spec.guaranteed_stop()?;
        let reference = self
            .closing_price_at(
                exec.account,
                exec.market,
                after,
                priced.mid,
                priced.fx,
                market.stress.level,
                self.best_price_share(exec.account),
                self.toxicity_add_on_bps(exec.account),
            )
            .ok()?;
        self.guaranteed_rate_tenth_bps(exec.market, spec, after.qty.is_positive(), level, reference)
    }

    /// Checks an order's flag at placement: from `V97` only a market order that may open a position, naming a
    /// stop loss, in a market that offers guaranteed stops.
    /// Error cases:
    /// - a flag before `V97`, with no stop loss, on a limit or stop order, or in a market with no spec
    pub(crate) fn check_named_guaranteed(&self, req: &OrderRequest) -> Result<(), Reject> {
        if !req.guaranteed_stop {
            return Ok(());
        }
        if req.stop_loss.is_none() || req.trail_bps.is_some() {
            return Err(unavailable("a guaranteed stop needs a stop loss and no trail"));
        }
        if !matches!(req.kind, OrderKind::Market { .. }) {
            return Err(unavailable("only a market order carries a guaranteed stop"));
        }
        self.guaranteed_spec(req.market).map(|_| ())
    }

    /// Checks an order's guaranteed stop against the closing price of the position its priced fill leaves,
    /// `reference`, before anything is booked; its cap and margin are checked with the fill's risk.
    /// Error cases:
    /// - a level `Engine::check_guaranteed_distance` refuses
    pub(crate) fn check_order_guaranteed(
        &self,
        req: &OrderRequest,
        long: bool,
        reference: Fixed,
    ) -> Result<(), Reject> {
        let Some(NamedStop { level, guaranteed: true }) = req.named_stop() else { return Ok(()) };
        let spec = self.guaranteed_spec(req.market)?;
        self.check_guaranteed_distance(req.market, spec, long, level, reference)
    }

    /// The level of the guaranteed stop the account's position in `exec`'s market holds once the fill leaves
    /// it at `after` units: the order's, where it names a stop loss for a position on its side; else the one the
    /// position holds, while it stays on the side it was.
    pub(crate) fn guaranteed_stop_after(&self, exec: &Exec, after: Fixed) -> Option<Fixed> {
        if self.protocol_version < ProtocolVersion::V97 || after.is_zero() {
            return None;
        }
        let acct = &self.accounts[&exec.account];
        match exec.named_stop {
            Some(stop) if after.signum() == exec.side.sign() => stop.guaranteed.then_some(stop.level),
            _ if after.signum() == acct.position(exec.market).qty.signum() => {
                acct.levels.get(&exec.market).filter(|levels| levels.guaranteed).and_then(|levels| levels.stop_loss)
            }
            _ => None,
        }
    }

    /// Checks the guaranteed stops `exec`'s fill leaves, `after` units held with a stop at `stop`, keep within
    /// the caps: the notional it adds over what the position's stop holds now.
    /// Error cases:
    /// - a cap `Engine::check_guaranteed_caps` refuses
    pub(crate) fn check_guaranteed_growth(
        &self,
        account: AccountId,
        market: MarketId,
        after: Fixed,
        stop: Option<Fixed>,
    ) -> Result<(), Reject> {
        let Some(level) = stop else { return Ok(()) };
        let delta = after.abs().mul_rounded(level, Rounding::Up) - self.guaranteed_contribution(account, market);
        if delta.is_positive() { self.check_guaranteed_caps(market, delta) } else { Ok(()) }
    }
}

/// `distance_bps` times `multiple_bps` of one, rounded up, and at least `distance_bps`.
fn widened(distance_bps: i64, multiple_bps: i64) -> i64 {
    let widened = (i128::from(distance_bps) * i128::from(multiple_bps) + 9_999) / 10_000;
    distance_bps.max(i64::try_from(widened).unwrap_or(i64::MAX))
}
