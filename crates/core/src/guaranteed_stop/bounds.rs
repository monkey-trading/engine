//! The bounds a listed market's guaranteed-stop spec moves within: premium, minimum distance and gap budget
//! from their launch values to twice them, the cap from one up to its launch value, and every cap within the
//! headroom the parameters leave.

use crate::engine::Engine;
use crate::guaranteed_stop::GuaranteedStopSpec;
use crate::listing_bounds::{LaunchBands, ListingNotice};
use crate::market::MarketSpec;
use crate::params::{MAX_RATE_BPS, ProtocolParams};
use crate::protocol::ProtocolVersion;

/// Checks `spec` is in range and within the bounds `launch` sets: a market's first spec, with no launch
/// spec before it, takes any in-range one and becomes its launch spec.
/// Error cases:
/// - a spec `GuaranteedStopSpec::validate` refuses
/// - a premium, distance or gap budget below its launch value or above twice it, or a cap above its launch value
pub fn check_spec_range(spec: &GuaranteedStopSpec, launch: Option<&GuaranteedStopSpec>) -> Result<(), String> {
    spec.validate()?;
    let Some(launch) = launch else { return Ok(()) };
    let within = |name: &str, value: i64, launch: i64| {
        if (launch..=launch.saturating_mul(2)).contains(&value) {
            Ok(())
        } else {
            Err(format!("guaranteed_stop.{name} {value} is outside its launch value {launch} to twice it"))
        }
    };
    within("premium_tenth_bps", spec.premium_tenth_bps, launch.premium_tenth_bps)?;
    within("min_distance_bps", spec.min_distance_bps, launch.min_distance_bps)?;
    within("gap_budget_bps", spec.gap_budget_bps, launch.gap_budget_bps)?;
    if spec.cap_bps > launch.cap_bps {
        return Err(format!("guaranteed_stop.cap_bps {} is above its launch value {}", spec.cap_bps, launch.cap_bps));
    }
    Ok(())
}

impl Engine {
    /// Checks a listing's guaranteed-stop spec against `launch`, the spec the market first named, and that its
    /// cap is within the headroom below the utilisation stress level 1 starts at.
    /// Error cases:
    /// - a spec outside `check_spec_range`'s bounds
    /// - a cap above the headroom the parameters in force leave
    pub(crate) fn check_guaranteed_listing(
        &self,
        spec: &GuaranteedStopSpec,
        launch: Option<&GuaranteedStopSpec>,
    ) -> Result<(), String> {
        check_spec_range(spec, launch)?;
        self.check_guaranteed_headroom(spec)
    }

    /// Checks `spec`'s cap is within the headroom the parameters in force leave, at any protocol version: a
    /// listing before `V97` may name a spec for its activation to take up.
    /// Error cases:
    /// - a cap above the headroom
    pub(crate) fn check_guaranteed_headroom(&self, spec: &GuaranteedStopSpec) -> Result<(), String> {
        let Some(params) = &self.params else { return Ok(()) };
        let headroom = params.guaranteed_stop_headroom_bps();
        if spec.cap_bps > headroom {
            return Err(format!(
                "guaranteed_stop.cap_bps {} is above the headroom {headroom} below stress level 1",
                spec.cap_bps
            ));
        }
        Ok(())
    }

    /// Checks every listed market's cap fits the headroom `params` would leave.
    /// Error cases:
    /// - a market whose cap is above it
    pub(crate) fn check_guaranteed_caps_fit(&self, params: &ProtocolParams) -> Result<(), String> {
        let headroom = params.guaranteed_stop_headroom_bps();
        match self.markets.iter().find(|(_, market)| market.spec.guaranteed_stop.is_some_and(|g| g.cap_bps > headroom))
        {
            Some((id, _)) => Err(format!("market {id}'s guaranteed-stop cap is above the headroom {headroom}")),
            None => Ok(()),
        }
    }

    /// On an activation carrying the log to `V97` from before it: takes each listed market's guaranteed-stop
    /// spec, where it names one, as its launch spec.
    pub(crate) fn start_guaranteed_stops(&mut self, version: ProtocolVersion) {
        if self.protocol_version >= ProtocolVersion::V97 || version < ProtocolVersion::V97 {
            return;
        }
        for (id, market) in self.markets.iter() {
            let launch = self
                .operator_bounds
                .launch_bands
                .get_mut(id)
                .expect("V52's activation records every market listed then, and each first listing after it");
            launch.guaranteed_stop = market.spec.guaranteed_stop;
        }
    }

    /// Checks a notice's guaranteed-stop spec, if it names one, against the market's `launch` bands.
    /// Error cases:
    /// - before `V97`, or a spec `Engine::check_guaranteed_listing` refuses
    pub(crate) fn check_guaranteed_notice(&self, notice: &ListingNotice, launch: &LaunchBands) -> Result<(), String> {
        let Some(guaranteed) = &notice.guaranteed_stop else { return Ok(()) };
        if self.protocol_version < ProtocolVersion::V97 {
            return Err(format!("a guaranteed stop notice needs protocol {:?}", ProtocolVersion::V97));
        }
        self.check_guaranteed_listing(guaranteed, launch.guaranteed_stop.as_ref())
    }

    /// Checks a market's first listing's guaranteed-stop spec.
    /// Error cases:
    /// - a spec `Engine::check_guaranteed_listing` refuses
    pub(crate) fn check_guaranteed_first_listing(&self, spec: &MarketSpec) -> Result<(), String> {
        spec.guaranteed_stop.as_ref().map_or(Ok(()), |guaranteed| self.check_guaranteed_listing(guaranteed, None))
    }

    /// The first guaranteed-stop spec a listed market names is its launch spec.
    pub(crate) fn record_launch_guaranteed_stop(&mut self, spec: &MarketSpec) {
        if self.protocol_version >= ProtocolVersion::V97
            && let Some(launch) = self.operator_bounds.launch_bands.get_mut(&spec.id)
        {
            launch.guaranteed_stop = launch.guaranteed_stop.or(spec.guaranteed_stop);
        }
    }
}

impl ProtocolParams {
    /// The most a share of a house cap may be for guaranteed stops, in bps: the headroom below the house
    /// utilisation stress level 1 starts at, or the whole cap when it names none.
    pub fn guaranteed_stop_headroom_bps(&self) -> i64 {
        let started_at = self.stress_levels.get(1).and_then(|level| level.trigger.as_ref()?.utilisation_bps);
        (MAX_RATE_BPS - started_at.unwrap_or(0).clamp(0, MAX_RATE_BPS)).max(0)
    }

    /// Checks the total cap on guaranteed stops is within the headroom.
    /// Error cases:
    /// - a cap outside 0..=headroom bps
    pub(crate) fn check_guaranteed_cap(&self) -> Result<(), String> {
        let headroom = self.guaranteed_stop_headroom_bps();
        if (0..=headroom).contains(&self.guaranteed_stop_total_cap_bps) {
            return Ok(());
        }
        Err(format!("guaranteed_stop_total_cap_bps must be in 0..={headroom}"))
    }
}
