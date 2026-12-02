//! A relisting's change to a listed market's guaranteed-stop spec, held to a notice or a vote.

use crate::engine::Engine;
use crate::listing_bounds::{LaunchBands, ListingNotice};
use crate::market::MarketSpec;
use crate::protocol::ProtocolVersion;

impl Engine {
    /// Checks a relisting's change to a listed market's guaranteed-stop spec, from `V97`: within its launch
    /// bounds, and unless `voted` named by a notice in force. Returns whether a notice's value is spent.
    /// Error cases:
    /// - a spec removed, or outside `Engine::check_guaranteed_listing`'s bounds
    /// - unless `voted`, a change no notice in force names
    pub(crate) fn check_guaranteed_change(
        &self,
        spec: &MarketSpec,
        listed: &MarketSpec,
        launch: &LaunchBands,
        notice: Option<&ListingNotice>,
        voted: bool,
    ) -> Result<bool, String> {
        if spec.guaranteed_stop == listed.guaranteed_stop {
            return Ok(false);
        }
        // Before `V97` a listing may name a spec for its activation to take up, within the bounds a first one has.
        if self.protocol_version < ProtocolVersion::V97 {
            self.check_guaranteed_first_listing(spec)?;
            return Ok(false);
        }
        let guaranteed =
            spec.guaranteed_stop.ok_or("a listed market keeps its guaranteed-stop spec once it names one")?;
        self.check_guaranteed_listing(&guaranteed, launch.guaranteed_stop.as_ref())?;
        if voted {
            return Ok(false);
        }
        let named = notice.filter(|notice| notice.guaranteed_stop == Some(guaranteed));
        self.check_noticed(spec.id, "guaranteed stop", named)?;
        Ok(true)
    }
}
