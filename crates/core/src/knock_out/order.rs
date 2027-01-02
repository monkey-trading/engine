//! A trader's order in a knock-out market, turned into the underlying's direction.

use crate::Fixed;
use crate::command::{OrderKind, OrderRequest};
use crate::engine::Engine;
use crate::event::Reject;
use crate::fixed::Rounding;
use crate::knock_out::KnockOutSpec;
use crate::levels::PositionLevels;
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId, Side};

fn unavailable(reason: &str) -> Reject {
    Reject::KnockOutUnavailable { reason: reason.into() }
}

impl Engine {
    /// `market`'s knock-out terms, from `V103`, `None` for a market that is not one.
    pub(crate) fn knock_out_spec(&self, market: MarketId) -> Option<KnockOutSpec> {
        self.markets.get(&market)?.spec.knock_out().filter(|_| self.protocol_version >= ProtocolVersion::V103)
    }

    /// Refuses `markets` any that is a knock-out market or, from `V107`, a binary, which trade by single market
    /// orders alone: a multi-leg order and a pair of resting orders bypass the order boundary that turns a knock-out
    /// order or fills a bet.
    /// Error cases:
    /// - a market that is a knock-out or a binary
    pub(crate) fn refuse_single_order_markets(&self, markets: &[MarketId]) -> Result<(), Reject> {
        if markets.iter().any(|market| self.binary_spec(*market).is_some()) {
            return Err(Reject::BinaryUnavailable { reason: "a binary market takes single market orders only".into() });
        }
        match markets.iter().any(|market| self.knock_out_spec(*market).is_some()) {
            true => Err(unavailable("a knock-out market takes single market orders only")),
            false => Ok(()),
        }
    }

    /// Checks a trader's order in a knock-out market and turns it into the underlying's direction: its side is the
    /// side the engine trades the underlying on, and a sell only reduces. `None` for a market that is not a
    /// knock-out, whose order is left as it is.
    /// Error cases:
    /// - an order that is not a market order
    /// - a buy that is reduce-only, names no stop loss or does not flag it guaranteed, names a trail, or, on a
    ///   position held, names another level than the one held
    /// - a sell with no position to reduce, or one that names a level
    pub(crate) fn knock_out_order(&self, req: &OrderRequest) -> Result<Option<OrderRequest>, Reject> {
        let Some(spec) = self.knock_out_spec(req.market) else { return Ok(None) };
        if !matches!(req.kind, OrderKind::Market { .. }) {
            return Err(unavailable("a knock-out market takes market orders only"));
        }
        // An account never credited reaches the order's own refusal, which names its lack of funds.
        let Some(acct) = self.accounts.get(&req.account) else { return Ok(None) };
        let held = acct.position(req.market);
        match req.side {
            Side::Buy => {
                if req.reduce_only {
                    return Err(unavailable("a buy opens a knock-out and only a sell reduces"));
                }
                if req.trail_bps.is_some() || req.stop_loss.is_none() || !req.guaranteed_stop {
                    return Err(unavailable("a buy names the knock-out's level as its guaranteed stop"));
                }
                if !held.qty.is_zero()
                    && acct.levels.get(&req.market).and_then(|levels| levels.stop_loss) != req.stop_loss
                {
                    return Err(unavailable("an add names the level the position holds"));
                }
            }
            Side::Sell => {
                if held.qty.is_zero() {
                    return Err(unavailable("a sell only reduces a knock-out and there is no position"));
                }
                if req.take_profit.is_some()
                    || req.stop_loss.is_some()
                    || req.trail_bps.is_some()
                    || req.guaranteed_stop
                {
                    return Err(unavailable("a sell names no level"));
                }
            }
        }
        Ok(Some(OrderRequest {
            side: spec.direction.underlying_side(req.side),
            reduce_only: req.reduce_only || req.side == Side::Sell,
            ..req.clone()
        }))
    }

    /// The levels a request leaves on `account`'s position in a knock-out `market`: the take profit it names with the
    /// guaranteed stop the position holds, which no request changes. `None` for a market that is not a knock-out.
    /// Error cases:
    /// - a request naming a stop loss, a trail or a guarantee
    pub(crate) fn knock_out_levels(
        &self,
        account: AccountId,
        market: MarketId,
        named: PositionLevels,
    ) -> Result<Option<PositionLevels>, Reject> {
        if self.knock_out_spec(market).is_none() {
            return Ok(None);
        }
        if named.stop_loss.is_some() || named.trail.is_some() || named.guaranteed {
            return Err(unavailable("a knock-out's level is fixed for the life of the position"));
        }
        let held = self.accounts.get(&account).and_then(|acct| acct.levels.get(&market)).copied().unwrap_or_default();
        Ok(Some(PositionLevels { take_profit: named.take_profit, ..held }))
    }

    /// The nearest level a knock-out buy of `account`'s may name: it meets the guaranteed-stop distance and the
    /// market's ordinary level distance, whichever is wider, from `reference`, the closing price it triggers on, and
    /// the account's tier floor from `price`, the price the order opens at.
    pub(crate) fn nearest_knock_out_level_to(
        &self,
        account: AccountId,
        market: MarketId,
        spec: crate::guaranteed_stop::GuaranteedStopSpec,
        long: bool,
        reference: Fixed,
        price: Fixed,
    ) -> Fixed {
        let bps = self
            .guaranteed_min_distance_bps(market, spec)
            .max(self.markets[&market].spec.min_level_distance_bps().unwrap_or(0));
        let distance = reference.mul_bps_rounded(bps, Rounding::Up);
        let floor = price.mul_bps_rounded(self.margin_floor_bps(account), Rounding::Up);
        match long {
            true => (reference - distance).min(price - floor),
            false => (reference + distance).max(price + floor),
        }
    }

    /// Checks an add's held `level` as a new one is: it lies no nearer `price`, the price the add fills at, and
    /// `reference`, the closing price it triggers on, than the largest of the tier's margin floor, the market's
    /// minimum level distance and its guaranteed-stop distance, whatever the position held it at, and a bear's lies
    /// within twice `reference`.
    /// Error cases:
    /// - a level nearer than that distance, which leaves the add refused until the position is closed and reopened
    /// - as `check_knock_out_level`
    pub(crate) fn check_knock_out_add(
        &self,
        account: AccountId,
        market: MarketId,
        long: bool,
        level: Fixed,
        reference: Fixed,
        price: Fixed,
    ) -> Result<(), Reject> {
        self.check_knock_out_level(account, market, long, level, reference, price)?;
        let Some(spec) = self.markets[&market].spec.guaranteed_stop() else { return Ok(()) };
        let nearest = self.nearest_knock_out_level_to(account, market, spec, long, reference, price);
        match if long { level <= nearest } else { level >= nearest } {
            true => Ok(()),
            false => {
                Err(unavailable("an add needs the held level as far from the price as a new level, so close first"))
            }
        }
    }

    /// Checks a knock-out's new level against its account's tier and, for a bear, its bound: from `V103` the level
    /// lies at least the margin floor of the account's tier away from `price`, the price the order opens at, so a
    /// tier caps a knock-out's leverage as it caps a CFD's; and a bear's level lies at most as far above `reference`,
    /// the closing price it triggers on, as the distance at which the margin equals the notional (a bull's level
    /// lies above zero by its input bound).
    /// Error cases:
    /// - a level nearer `price` than the tier's margin floor, naming the tier
    /// - a short's level above twice `reference`
    pub(crate) fn check_knock_out_level(
        &self,
        account: AccountId,
        market: MarketId,
        long: bool,
        level: Fixed,
        reference: Fixed,
        price: Fixed,
    ) -> Result<(), Reject> {
        if self.knock_out_spec(market).is_none() {
            return Ok(());
        }
        let floor_bps = self.margin_floor_bps(account);
        if floor_bps > 0 {
            let distance = price.mul_bps_rounded(floor_bps, Rounding::Up);
            let far = if long { level <= price - distance } else { level >= price + distance };
            if !far {
                let tier = self.volume_tier(account);
                return Err(Reject::KnockOutUnavailable {
                    reason: format!(
                        "tier {tier} holds a knock-out's level at least {floor_bps} bps from the price it opens at"
                    ),
                });
            }
        }
        // From `V102` a guaranteed stop lies within the market's maximum distance, widened by stress, which a knock-out's
        // level, a guaranteed stop, keeps too; with a tier floor beyond it no level is allowed.
        if let Some(spec) = self.markets[&market].spec.guaranteed_stop() {
            // Against the maximum as the spec names it, so the refusal does not come and go with the stress level.
            if spec.max_distance_bps.is_some_and(|max| floor_bps > max) {
                let tier = self.volume_tier(account);
                return Err(unavailable(&format!(
                    "tier {tier}'s margin floor is wider than the market's maximum distance"
                )));
            }
            self.check_guaranteed_max_distance(market, spec, long, level, reference)?;
        }
        if long {
            return Ok(());
        }
        if level > reference.mul_rounded(Fixed::from_int(2), Rounding::Down) {
            return Err(unavailable(
                "a knock-out's margin is at most its notional: the level lies within twice the price",
            ));
        }
        Ok(())
    }
}
