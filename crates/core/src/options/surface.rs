//! A surface's smile and the operator's `SetOptionSurface`.

use crate::Fixed;
use crate::engine::Engine;
use crate::fixed::Rounding;
use crate::fixed::{WIDE_ONE, from_q, ln_q, mul_div_nearest, qmul, to_q};
use crate::options::{OptionConfig, OptionSurface, SurfaceChange, check_whole_millisecond};
use crate::protocol::ProtocolVersion;
use crate::types::{MarketId, Millis};

/// The volatility an option struck at `strike` is priced at, with `spot` the underlying's index: the
/// surface's smile at `k = ln(strike / spot)`, clamped into the configuration's bounds.
pub fn vol_at(config: &OptionConfig, surface: &OptionSurface, spot: Fixed, strike: Fixed) -> Option<Fixed> {
    let moneyness = ln_q(mul_div_nearest(to_q(strike), WIDE_ONE, to_q(spot))?)?;
    let smile = to_q(surface.level)
        + qmul(to_q(surface.skew), moneyness)
        + qmul(to_q(surface.curvature), qmul(moneyness, moneyness));
    Some(from_q(smile).clamp(config.min_vol, config.max_vol))
}

impl Engine {
    /// The surface in force for `underlying`'s options expiring at `expiry_ms`.
    pub fn option_surface(&self, underlying: MarketId, expiry_ms: Millis) -> Option<&OptionSurface> {
        self.options.get(underlying, expiry_ms)
    }

    /// The option bounds in force, once the parameters name them.
    pub(crate) fn option_config(&self) -> Option<&OptionConfig> {
        self.params.as_ref()?.options.as_ref()
    }

    /// Sets the surface of `underlying`'s `expiry`, at the sequenced time, and reprices that expiry's
    /// series from the underlying's mark.
    /// Error cases:
    /// - before `V104`, or while the parameters name no option bounds
    /// - an expiry that is not a whole millisecond, that no listed series of `underlying` has, or that has passed
    /// - a level outside the bounds' range, a skew past `max_skew`, a curvature outside `0..=max_curvature`
    /// - a level, skew or curvature that moves from the surface it replaces faster than the bounds allow
    ///   (`OptionConfig::max_level_step`)
    pub(crate) fn set_option_surface(&mut self, change: &SurfaceChange) -> Result<(), String> {
        let SurfaceChange { underlying, expiry, level, skew, curvature } = *change;
        if self.protocol_version < ProtocolVersion::V104 {
            return Err(format!("an option surface needs protocol {:?}", ProtocolVersion::V104));
        }
        let config = *self.option_config().ok_or("the parameters name no option bounds")?;
        check_whole_millisecond(expiry)?;
        let expiry_ms = expiry.timestamp_millis();
        if expiry_ms <= self.now {
            return Err("the expiry has passed".into());
        }
        let listed = self.markets.values().any(|market| {
            market.spec.option.as_ref().is_some_and(|o| o.underlying == underlying && o.expiry_ms() == expiry_ms)
        });
        if !listed {
            return Err(format!("no option series of market {underlying} expires at {expiry}"));
        }
        if !(config.min_vol..=config.max_vol).contains(&level) {
            return Err("the surface's level is outside the option bounds".into());
        }
        if skew.abs() > config.max_skew || !(Fixed::ZERO..=config.max_curvature).contains(&curvature) {
            return Err("the surface's skew or curvature is outside the option bounds".into());
        }
        if let Some(held) = self.options.get(underlying, expiry_ms) {
            // Bounds may have tightened since the held surface was set: movement counts from where it sits inside
            // them now, so a surface outside the new bounds can always be replaced by one inside.
            let held_level = held.level.clamp(config.min_vol, config.max_vol);
            let held_skew = held.skew.clamp(-config.max_skew, config.max_skew);
            let held_curvature = held.curvature.clamp(Fixed::ZERO, config.max_curvature);
            // What may move since the held surface: its range's share of one lifetime that has passed.
            let elapsed = Fixed::from_raw(i128::from((self.now - held.set_at_ms).clamp(0, config.surface_ttl_ms)));
            let lifetime = Fixed::from_raw(i128::from(config.surface_ttl_ms));
            let share = |range: Fixed| range.mul_div(elapsed, lifetime, Rounding::Down);
            if (level - held_level).abs() > share(config.max_level_step)
                || (skew - held_skew).abs() > share(config.max_skew.mul_int(2))
                || (curvature - held_curvature).abs() > share(config.max_curvature)
            {
                return Err("the surface moves faster than the option bounds allow".into());
            }
        }
        self.options.set(underlying, expiry_ms, OptionSurface { level, skew, curvature, set_at_ms: self.now });
        if let Some(spot) = self.markets.get(&underlying).and_then(|market| market.mark) {
            self.mark_options(underlying, spot, Some(expiry_ms));
        }
        Ok(())
    }
}
