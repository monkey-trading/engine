//! Computes the margin a listed market charges from single members of its spec (`LazySpec`).
//!
//! Rust takes a method of `LazySpec` itself before it looks through `Deref` to `MarketSpec`. So each method here has
//! the name of the `MarketSpec` method whose value it gives, and a call on a `LazySpec` runs this method. The method
//! reads only the members it needs. While the spec is held as its canonical JSON, it reads them from that JSON.
//!
//! The member readers are in `market/lazy.rs`. Reading any other part of the spec through `Deref` decodes the whole
//! spec.

use crate::Fixed;
use crate::fixed::Rounding;
use crate::market::{LazySpec, floored_margin, max_leverage, staircase, tier_margin};
use crate::volume_tier::TierMargin;

impl LazySpec {
    /// Returns the margin required for a position of `notional`, of either sign (`MarketSpec::margin_for`). Each band's
    /// charge is rounded as `rounding` says.
    pub fn margin_for(&self, notional: Fixed, rounding: Rounding) -> Fixed {
        staircase(self.margin_tiers(), Fixed::ZERO, notional.abs(), rounding)
    }

    /// Returns the margin a volume tier's `margin` sets on the market's bands (`MarketSpec::tier_margin_for`). On a
    /// knock-out market, the result keeps only the weekend rate.
    pub fn tier_margin_for(&self, margin: TierMargin) -> TierMargin {
        tier_margin(self.knock_out().is_some(), margin)
    }

    /// Returns the margin required for a position of `notional`, of either sign, with each band charging the rate
    /// `margin` sets (`MarketSpec::floored_margin_for`). Each band's charge is rounded as `rounding` says.
    pub fn floored_margin_for(&self, notional: Fixed, margin: TierMargin, rounding: Rounding) -> Fixed {
        floored_margin(self.margin_tiers(), notional, margin, rounding)
    }

    /// Returns the maximum leverage a position in the market can take or approach, with each band charged as `margin`
    /// charges it (`MarketSpec::max_leverage`). The result is rounded down.
    pub fn max_leverage(&self, margin: TierMargin) -> Fixed {
        max_leverage(self.margin_tiers(), margin)
    }
}
