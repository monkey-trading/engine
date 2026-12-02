//! Setting a guaranteed stop: what an order or a levels request may flag, and what it is checked against.

use crate::Fixed;
use crate::account::Position;
use crate::command::{OrderKind, OrderRequest};
use crate::engine::Engine;
use crate::event::Reject;
use crate::execution::Exec;
use crate::fixed::Rounding;
use crate::guaranteed_stop::GuaranteedStopSpec;
use crate::levels::PositionLevels;
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId};

/// The stop loss an order names, and whether it guarantees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
            .guaranteed_stop
            .ok_or_else(|| unavailable("the market offers no guaranteed stops"))
    }

    /// How far from its closing price a guaranteed stop in `market` must lie now, in bps of that price: the
    /// spec's distance, or the market's stress level's size-spread multiple of it where that is larger.
    fn guaranteed_min_distance_bps(&self, market: MarketId, spec: GuaranteedStopSpec) -> i64 {
        let params = self.params.as_ref().expect("callers check params are set");
        let level = self.markets[&market].stress.level;
        let multiple = i128::from(params.stress_levels[level].size_spread_multiplier_bps.max(0));
        let widened = (i128::from(spec.min_distance_bps) * multiple + 9_999) / 10_000;
        spec.min_distance_bps.max(i64::try_from(widened).unwrap_or(i64::MAX))
    }

    /// Checks `level` lies at least `market`'s guaranteed-stop distance now beyond `reference`, the closing
    /// price of a position that is long when `long`.
    /// Error cases:
    /// - a level short of that distance, or on the other side of `reference`, as `Reject::GuaranteedStopTooClose`
    fn check_guaranteed_distance(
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
        if far { Ok(()) } else { Err(Reject::GuaranteedStopTooClose { level, min_distance_bps, reference }) }
    }

    /// Checks a levels request may flag `levels`' stop loss guaranteed on `account`'s position `pos` in
    /// `market`, which holds `held`: nothing is checked of a stop that stays as it is, or is not guaranteed.
    /// While the market cannot trade only a guaranteed stop moved further away is accepted. The cap and the
    /// margin are checked where the stop's notional or premium grows.
    /// Error cases:
    /// - a flag with no stop loss, or in a market with no spec, or before `V97`
    /// - the market shut or unpriced and the stop new or moved nearer
    /// - a level `Engine::check_guaranteed_distance` refuses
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
            }
        }
        let current = self.guaranteed_contribution(account, market);
        let delta = pos.qty.abs().mul_rounded(level, Rounding::Up) - current;
        // Moving a stop further away leaves the house's exposure to the gap where it was.
        if delta.is_positive() && !moves_further(held, levels, long) {
            self.check_guaranteed_caps(market, delta)?;
        }
        let acct = &self.accounts[&account];
        let grown = self.guaranteed_premium(market, pos.qty, level)
            - held
                .stop_loss
                .filter(|_| held.guaranteed)
                .map_or(Fixed::ZERO, |held| self.guaranteed_premium(market, pos.qty, held));
        if grown.is_positive() {
            let (equity, required) = self.equity_and_initial_margin_now(account, acct);
            if equity < required + grown {
                return Err(Reject::InsufficientMargin { equity, required: required + grown });
            }
        }
        Ok(())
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
