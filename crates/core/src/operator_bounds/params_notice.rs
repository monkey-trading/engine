//! The operator's notice of new parameters, and the stress parameters a notice names together.

use serde::{Deserialize, Serialize};

use crate::binary::BinaryParams;
use crate::corporate::CorporateBounds;
use crate::holding_fee::CurvePoint;
use crate::options::OptionConfig;
use crate::params::{ProtocolParams, Rollover, StressLevel};
use crate::portfolio::PortfolioGrid;
use crate::pre_open::PreOpenWindows;
use crate::toxicity::ScoreTier;
use crate::types::Millis;
use crate::volume_tier::VolumeTier;

/// The operator's notice of new rates: each named value may take effect in a `SetParams` from
/// `effective_at` on, once.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ParamsNotice {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profit_fee_bps: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closeout_level_bps: Option<i64>,
    /// From `V49`, new stress parameters, left out of the encoding when none are named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stress: Option<StressSettings>,
    /// From `V54`, new toxicity score tiers, left out of the encoding when none are named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score_tiers: Option<Vec<ScoreTier>>,
    /// From `V55`, a new profit fee curve, left out of the encoding when none is named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profit_fee_curve: Option<Vec<CurvePoint>>,
    /// From `V59`, a new volume tier table, left out of the encoding when none is named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_tiers: Option<Vec<VolumeTier>>,
    /// From `V76`, a new rollover time, left out of the encoding when none is named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollover: Option<Rollover>,
    /// From `V76`, new corporate action bounds, left out of the encoding when none are named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corporate_bounds: Option<CorporateBounds>,
    /// From `V81`, a new portfolio grid, left out of the encoding when none is named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub portfolio_grid: Option<PortfolioGrid>,
    /// From `V104`, new option bounds, left out of the encoding when none are named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<OptionConfig>,
    /// From `V107`, new binary parameters, left out of the encoding when none are named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binaries: Option<Box<BinaryParams>>,
    /// From `V112`, new pre-open windows, left out of the encoding when none are named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_open: Option<PreOpenWindows>,
    /// The sequenced time the new values may apply from.
    pub effective_at: Millis,
}

/// The stress parameters, which together decide when a market reaches a level and how long it is
/// held there: the levels with their spreads and triggers, the move window and the cooldown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct StressSettings {
    pub levels: Vec<StressLevel>,
    pub move_window_ms: i64,
    pub cooldown_ms: i64,
}

impl StressSettings {
    /// The stress parameters `params` sets.
    pub fn of(params: &ProtocolParams) -> Self {
        Self {
            levels: params.stress_levels.clone(),
            move_window_ms: params.stress_move_window_ms,
            cooldown_ms: params.stress_cooldown_ms,
        }
    }
}

impl ParamsNotice {
    /// Whether the notice names no value left to apply.
    pub(super) fn names_nothing(&self) -> bool {
        self.profit_fee_bps.is_none()
            && self.closeout_level_bps.is_none()
            && self.stress.is_none()
            && self.score_tiers.is_none()
            && self.profit_fee_curve.is_none()
            && self.volume_tiers.is_none()
            && self.rollover.is_none()
            && self.corporate_bounds.is_none()
            && self.portfolio_grid.is_none()
            && self.options.is_none()
            && self.binaries.is_none()
            && self.pre_open.is_none()
    }
}
