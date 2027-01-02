//! Earned leverage. From `V64` a volume tier's margin floor raises each margin band of the account's
//! initial requirement to at least the floor (`Engine::equity_and_initial_requirement_at`), so a fresh wallet
//! can be held to 20x. From `V106` a tier's margin discount takes a share off every market band first, rounded up
//! to the bp, so a higher tier opens at more than the market's own leverage; the weekend margin is a rate the
//! discount does not lower, and the floor is the least a discounted band charges. The discount in force is capped
//! by the close-out level in force, so a discounted requirement never opens an account below its close-out level.
//! The initial requirement admits fills that add risk and withdrawals; a close-out on a price move reads the market's
//! bands alone, so a falling tier closes nothing out, and a weekend gap's start reads the discount of the tier at the
//! gap, the weekend rate undiscounted, as the lead window admitted it. Floors move only with the table (`bounds`), never below launch's, and
//! discounts never above launch's or falling with the tier.
//!
//! The account's margin standing, `Engine::margin_standing`, gives the maximum leverage of each listed market other
//! than binary strikes and option series. That leverage is read at the bands that the account's tier charges,
//! including the tier's floor and discount. While a market's weekend margin applies, each band is raised to at least
//! the weekend rate. A knock-out market's maximum leverage reads the tier's floor alone. An order's preview gives the
//! initial requirement after the fill at the tier's bands.

use crate::engine::Engine;
use crate::protocol::ProtocolVersion;
use crate::types::AccountId;
use crate::volume_tier::VolumeTier;

/// The largest margin discount a tier may name: half of every band, so an account at the close-out level of 50% the
/// launch parameters set can open at it, at the close-out level and no lower.
pub(super) const MAX_MARGIN_DISCOUNT_BPS: i64 = 5_000;
const BPS: i64 = 10_000;

/// The rates an account's margin bands charge in its initial requirement: each band's rate less the tier's discount,
/// rounded up to the bp, and at least the weekend margin's where one applies and the tier's floor. With none of the
/// three, a band charges its own rate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TierMargin {
    /// The least rate a discounted band charges, in bps.
    pub floor_bps: i64,
    /// The share taken off a band's rate before the floor, in bps.
    pub discount_bps: i64,
    /// The least rate a band charges, in bps, whatever the discount: a market's weekend margin while it applies, which
    /// the gap's close-out reads in full.
    pub weekend_bps: i64,
}

impl TierMargin {
    /// The bands as listed: no floor, no discount.
    pub const NONE: TierMargin = TierMargin { floor_bps: 0, discount_bps: 0, weekend_bps: 0 };

    /// Bands charged at least `floor_bps`, with no discount.
    pub const fn floor(floor_bps: i64) -> Self {
        TierMargin { floor_bps, ..Self::NONE }
    }

    /// The same margin with each band charging at least `weekend_bps`, which the discount does not lower.
    pub fn over(self, weekend_bps: i64) -> Self {
        TierMargin { weekend_bps: self.weekend_bps.max(weekend_bps), ..self }
    }

    /// The rate a band listed at `bps` charges: `max(ceil(bps x (1 - discount)), weekend, floor)`.
    pub fn rate(self, bps: i64) -> i64 {
        let kept = i128::from(BPS - self.discount_bps.clamp(0, BPS));
        let discounted = (i128::from(bps.max(0)) * kept + i128::from(BPS) - 1) / i128::from(BPS);
        i64::try_from(discounted).unwrap_or(i64::MAX).max(self.weekend_bps).max(self.floor_bps)
    }
}

/// The margin floors `V64`'s activation gives a table, by tier: 5% at tier 0 (20x) and 2% at tier 1
/// (50x); the tiers above take none, so they trade at the market's own bands.
pub const ACTIVATION_MARGIN_FLOORS_BPS: [i64; 2] = [500, 200];

impl Engine {
    /// The margin floor `tier`, a tier of the table in force, sets on an initial requirement: from `V64` its own, and
    /// zero before it or with no table. A knock-out's level reads it too (`knock_out`), and no discount.
    pub(crate) fn margin_floor_of(&self, tier: Option<&VolumeTier>) -> i64 {
        match tier {
            Some(tier) if self.protocol_version >= ProtocolVersion::V64 => tier.margin_floor_bps,
            _ => 0,
        }
    }

    /// The margin floor `account`'s tier sets on its initial requirement now (`margin_floor_of`).
    pub(crate) fn margin_floor_bps(&self, account: AccountId) -> i64 {
        self.margin_floor_of(self.tier_in_force(account))
    }

    /// The margin `tier`, a tier of the table in force, sets on an initial requirement: its floor (`margin_floor_of`),
    /// from `V106` its discount too, at most what leaves the requirement at the close-out level in force (a restriction
    /// can raise the level over discounts set under a lower one), and none before them or with no table.
    pub(crate) fn tier_margin_of(&self, tier: Option<&VolumeTier>) -> TierMargin {
        let level_bps = self.params.as_ref().map_or(0, |params| params.closeout_level_bps);
        let discount_bps = match tier {
            Some(tier) if self.protocol_version >= ProtocolVersion::V106 => {
                tier.margin_discount_bps.min(BPS - level_bps).max(0)
            }
            _ => 0,
        };
        TierMargin { floor_bps: self.margin_floor_of(tier), discount_bps, weekend_bps: 0 }
    }

    /// The margin `account`'s tier sets on its initial requirement now (`tier_margin_of`).
    pub(crate) fn tier_margin(&self, account: AccountId) -> TierMargin {
        self.tier_margin_of(self.tier_in_force(account))
    }

    /// Starts earned leverage when `version` activates `V64` over the log: each tier of the table in
    /// force, and of the launch table that bounds it, takes the larger of the floor it names, which
    /// charged nothing before, and its floor by position (`ACTIVATION_MARGIN_FLOORS_BPS`).
    pub(crate) fn start_margin_floors(&mut self, version: ProtocolVersion) {
        if self.protocol_version >= ProtocolVersion::V64 || version < ProtocolVersion::V64 {
            return;
        }
        if let Some(params) = self.params.as_mut() {
            give_activation_floors(&mut params.volume_tiers);
        }
        if let Some(launch) = self.operator_bounds.launch_volume_tiers.as_mut() {
            give_activation_floors(launch);
        }
    }
}

/// Raises each tier of `tiers` to at least its floor by position (`ACTIVATION_MARGIN_FLOORS_BPS`); the
/// tiers past them keep theirs. Both are non-increasing by tier, so the result is too.
fn give_activation_floors(tiers: &mut [VolumeTier]) {
    for (tier, floor) in tiers.iter_mut().zip(ACTIVATION_MARGIN_FLOORS_BPS) {
        tier.margin_floor_bps = tier.margin_floor_bps.max(floor);
    }
}

/// Checks `tiers` names no margin discount before `V106`. The close-out level a discount is capped by is read where
/// it applies (`Engine::tier_margin_of`), so no parameter change, a fast-path restriction included, is refused for it.
/// Error cases:
/// - before `V106`, a table naming a margin discount
pub(crate) fn check_margin_discounts(tiers: &[VolumeTier], version: ProtocolVersion) -> Result<(), String> {
    if version < ProtocolVersion::V106 && names_margin_discounts(tiers) {
        return Err(format!("a tier margin discount needs protocol {:?}", ProtocolVersion::V106));
    }
    Ok(())
}

/// Whether any tier names a margin discount.
pub(crate) fn names_margin_discounts(tiers: &[VolumeTier]) -> bool {
    tiers.iter().any(|tier| tier.margin_discount_bps != 0)
}

/// Checks the tiers' margin discounts are within the engine's maximum, tier 0's is zero, and none falls with the
/// tier.
/// Error cases:
/// - a discount outside 0..=`MAX_MARGIN_DISCOUNT_BPS`, or tier 0's above zero
/// - a discount below that of the tier before it
pub(super) fn validate_margin_discounts(tiers: &[VolumeTier]) -> Result<(), String> {
    let max = MAX_MARGIN_DISCOUNT_BPS;
    if tiers.iter().any(|tier| !(0..=max).contains(&tier.margin_discount_bps))
        || tiers.first().is_some_and(|tier| tier.margin_discount_bps != 0)
        || tiers.windows(2).any(|pair| pair[0].margin_discount_bps > pair[1].margin_discount_bps)
    {
        return Err(format!("margin_discount_bps must be in 0..={max}, zero at tier 0, and never fall with the tier"));
    }
    Ok(())
}

/// Checks `tiers` names no margin discount above the one `launch` names for the same tier.
/// Error cases:
/// - a margin discount above its launch value
pub(super) fn within_launch_discounts(tiers: &[VolumeTier], launch: &[VolumeTier]) -> Result<(), String> {
    for (at, (tier, launched)) in tiers.iter().zip(launch).enumerate() {
        if tier.margin_discount_bps > launched.margin_discount_bps {
            return Err(format!(
                "volume tier {at}'s margin_discount_bps {} is above its launch value {}",
                tier.margin_discount_bps, launched.margin_discount_bps
            ));
        }
    }
    Ok(())
}
