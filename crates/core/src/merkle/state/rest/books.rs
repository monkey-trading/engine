//! From `V114`, the remaining-state leaf's staking, binaries and operator bounds parts: each as before but for the
//! collections in leaves of their own, the open epoch's time in office, the frozen models and each market's bounds.

use std::collections::BTreeMap;

use serde::Serialize;

use super::{Form, Part};
use crate::binary::{BinaryBook, BinaryUnderlying, ExpiryKind, FrozenModel, UnderlyingWindows, VolLevel};
use crate::corporate::{CappedDividend, CorporateBounds};
use crate::emissions::TokenUnits;
use crate::engine::Engine;
use crate::holding_fee::CurvePoint;
use crate::house_loss::LossTrigger;
use crate::listing_bounds::{LaunchBands, ListingNotice};
use crate::lodged::Lodged;
use crate::market::MarketSpec;
use crate::merkle::state::rest::lodged::Keyed;
use crate::merkle::{Lodging, Relaid};
use crate::operator_bounds::{LaunchRates, OperatorBounds, ParamsNotice, PendingRotation};
use crate::portfolio::PortfolioGrid;
use crate::protocol::ProtocolVersion;
use crate::staking::{Remirror, Staking, StakingCheckpoint, StakingConfig, Stint, UsdcUnits};
use crate::toxicity::ScoreTier;
use crate::types::{AccountId, MarketId, Millis};
use crate::volume_tier::VolumeTier;

/// Staking but for the time in office moved.
#[derive(Serialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub(in crate::merkle::state) struct StakingRest<'a> {
    config: &'a StakingConfig,
    epoch: u64,
    distributed: UsdcUnits,
    mirrored_through: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    completed_through: &'a Option<StakingCheckpoint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    office: Option<OfficeRest<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    staked_total: Option<TokenUnits>,
    #[serde(skip_serializing_if = "Option::is_none")]
    carried_through: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    remirror: &'a Option<Remirror>,
}

/// The open epoch's time in office but for the accounts' times and the stints moved. `served` stays in the
/// encoding, empty once they have moved, so a carried genesis still reads the source's staking from the leaf
/// (`carry::SourceView`).
#[derive(Serialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
struct OfficeRest<'a> {
    since: Millis,
    served: BTreeMap<AccountId, Millis>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "bounds", schemars(skip))]
    later: Vec<&'a Stint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    inherited_to: Option<Millis>,
}

/// The binaries' state but for the frozen models and each underlying's launch terms moved.
#[derive(Serialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub(in crate::merkle::state) struct BinaryBookRest<'a> {
    #[serde(skip_serializing_if = "is_zero_id")]
    next_offset: u32,
    #[serde(skip_serializing_if = "Keyed::is_empty")]
    levels: Keyed<'a, MarketId, VolLevel>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    #[cfg_attr(feature = "bounds", schemars(skip))]
    models: BTreeMap<u32, &'a FrozenModel>,
    #[serde(skip_serializing_if = "is_zero_id")]
    next_model: u32,
    #[serde(skip_serializing_if = "Keyed::is_empty")]
    windows: Keyed<'a, MarketId, UnderlyingWindows>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    week_steps: &'a BTreeMap<MarketId, crate::Fixed>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    listed_until: &'a BTreeMap<MarketId, BTreeMap<ExpiryKind, Millis>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    launch: Option<LaunchRest<'a>>,
}

/// The parameters binaries were launched with but for each underlying's terms moved.
#[derive(Serialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
struct LaunchRest<'a> {
    price_tick_bps: i64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "bounds", schemars(skip))]
    underlyings: Vec<&'a BinaryUnderlying>,
}

/// The operator's bounds but for each market's moved.
#[derive(Serialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub(in crate::merkle::state) struct OperatorBoundsRest<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    launch: &'a Option<LaunchRates>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "bounds", schemars(skip))]
    notice: Option<&'a Lodged<Option<ParamsNotice>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rotation: &'a Option<PendingRotation>,
    #[serde(skip_serializing_if = "crate::merkle::state::is_zero")]
    rotations: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    global_floor_set_at: Option<Millis>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    #[cfg_attr(feature = "bounds", schemars(skip))]
    markups: BTreeMap<MarketId, &'a Lodged<ListingNotice>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    #[cfg_attr(feature = "bounds", schemars(skip))]
    launch_bands: BTreeMap<MarketId, &'a LaunchBands>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    #[cfg_attr(feature = "bounds", schemars(skip))]
    proposed_listings: BTreeMap<MarketId, &'a MarketSpec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    launch_score_tiers: &'a Option<Vec<ScoreTier>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    launch_curve: &'a Option<Vec<CurvePoint>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    launch_volume_tiers: &'a Option<Vec<VolumeTier>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    launch_loss_triggers: &'a Option<Vec<LossTrigger>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    launch_corporate_bounds: &'a Option<CorporateBounds>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_rollover: Option<Millis>,
    #[serde(skip_serializing_if = "<[CappedDividend]>::is_empty")]
    capped_dividends: &'a [CappedDividend],
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "bounds", schemars(skip))]
    launch_grid: Option<&'a Lodged<Option<PortfolioGrid>>>,
}

fn is_zero_id(id: &u32) -> bool {
    *id == 0
}

impl Engine {
    /// The entries of one of a market's bounds maps that `V114`'s activation has still to move into the market's leaf.
    fn kept<'a, V>(&self, map: &'a BTreeMap<MarketId, V>) -> BTreeMap<MarketId, &'a V> {
        self.unmoved(map.iter(), |(market, _)| Relaid::MarketBounds(**market)).map(|(market, v)| (*market, v)).collect()
    }

    /// Staking's part of the remaining-state leaf.
    pub(in crate::merkle::state) fn staking_part(&self) -> Part<'_, Option<Staking>, Option<StakingRest<'_>>> {
        let whole = &self.staking;
        let Some(staking) = whole.as_ref().filter(|_| self.protocol_version >= ProtocolVersion::V114) else {
            return Part { form: Form::Whole(whole), empty: whole.is_none() };
        };
        let office = staking.office.as_ref().map(|office| OfficeRest {
            since: office.since,
            served: (self.unmoved(office.served.iter(), |(id, _)| Relaid::Served(**id)))
                .map(|(id, ms)| (*id, *ms))
                .collect(),
            later: (self.unmoved((0..).zip(&office.later), |(at, _)| Relaid::Stint(*at)))
                .map(|(_, stint)| stint)
                .collect(),
            inherited_to: office.inherited_to,
        });
        let rest = StakingRest {
            config: &staking.config,
            epoch: staking.epoch,
            distributed: staking.distributed,
            mirrored_through: staking.mirrored_through,
            completed_through: &staking.completed_through,
            office,
            staked_total: staking.staked_total,
            carried_through: staking.carried_through,
            remirror: &staking.remirror,
        };
        Part { form: Form::Rest(Some(rest)), empty: false }
    }

    /// The binaries' part of the remaining-state leaf.
    pub(in crate::merkle::state) fn binaries_part(&self) -> Part<'_, BinaryBook, BinaryBookRest<'_>> {
        let whole = &self.binaries;
        if self.protocol_version < ProtocolVersion::V114 {
            return Part { form: Form::Whole(whole), empty: whole.is_default() };
        }
        let launch = whole.launch.as_ref().map(|launch| LaunchRest {
            price_tick_bps: launch.price_tick_bps,
            underlyings: self.unmoved(launch.underlyings.iter(), |terms| Relaid::Launch(terms.market)).collect(),
        });
        let rest = BinaryBookRest {
            next_offset: whole.next_offset,
            levels: self.keyed(&whole.levels, |market| Lodging::Level(*market)),
            models: (self.unmoved(whole.models.iter(), |(id, _)| Relaid::Model(**id)))
                .map(|(id, model)| (*id, model))
                .collect(),
            next_model: whole.next_model,
            windows: self.keyed(&whole.windows, |market| Lodging::Windows(*market)),
            week_steps: &whole.week_steps,
            listed_until: &whole.listed_until,
            launch,
        };
        let empty = rest.next_offset == 0
            && rest.levels.is_empty()
            && rest.models.is_empty()
            && rest.next_model == 0
            && rest.windows.is_empty()
            && rest.week_steps.is_empty()
            && rest.listed_until.is_empty()
            && rest.launch.is_none();
        Part { form: Form::Rest(rest), empty }
    }

    /// The operator bounds' part of the remaining-state leaf.
    pub(in crate::merkle::state) fn bounds_part(&self) -> Part<'_, OperatorBounds, OperatorBoundsRest<'_>> {
        let whole = &self.operator_bounds;
        if self.protocol_version < ProtocolVersion::V114 {
            return Part { form: Form::Whole(whole), empty: whole.is_default() };
        }
        let rest = OperatorBoundsRest {
            launch: &whole.launch,
            notice: self.unlodged(&whole.notice, Lodging::ParamsNotice, Option::is_none),
            rotation: &whole.rotation,
            rotations: whole.rotations,
            global_floor_set_at: whole.global_floor_set_at,
            markups: self.kept(&whole.markups),
            launch_bands: self.kept(&whole.launch_bands),
            proposed_listings: self.kept(&whole.proposed_listings),
            launch_score_tiers: &whole.launch_score_tiers,
            launch_curve: &whole.launch_curve,
            launch_volume_tiers: &whole.launch_volume_tiers,
            launch_loss_triggers: &whole.launch_loss_triggers,
            launch_corporate_bounds: &whole.launch_corporate_bounds,
            last_rollover: whole.last_rollover,
            capped_dividends: &whole.capped_dividends,
            launch_grid: self.unlodged(&whole.launch_grid, Lodging::LaunchGrid, Option::is_none),
        };
        let empty = rest.launch.is_none()
            && rest.notice.is_none()
            && rest.rotation.is_none()
            && rest.rotations == 0
            && rest.global_floor_set_at.is_none()
            && rest.markups.is_empty()
            && rest.launch_bands.is_empty()
            && rest.proposed_listings.is_empty()
            && rest.launch_score_tiers.is_none()
            && rest.launch_curve.is_none()
            && rest.launch_volume_tiers.is_none()
            && rest.launch_loss_triggers.is_none()
            && rest.launch_corporate_bounds.is_none()
            && rest.last_rollover.is_none()
            && rest.capped_dividends.is_empty()
            && rest.launch_grid.is_none();
        Part { form: Form::Rest(rest), empty }
    }
}
