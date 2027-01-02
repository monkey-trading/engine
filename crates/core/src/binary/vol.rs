//! This module applies the operator's `SetBinaryVol`, which sets an underlying's 30-day volatility level. The level is
//! in basis points of one.
//!
//! The level prices every binary on the underlying, so the engine limits how far and how often the operator moves it.
//! In protocol versions up to `V106`, every set is rejected. In protocol version `V107` and later,
//! `Engine::set_binary_vol` rejects a set unless it meets each of these rules:
//!
//! - The parameters include binaries on the underlying, or a listed binary is on it. The model that applies to the
//!   underlying (`Engine::binary_model`) sets the other limits. `VolLevel::set` checks those limits.
//! - The level lies within the model's floor and ceiling, `atm_vol_floor_bps` and `atm_vol_ceiling_bps`.
//! - At least `MIN_SET_INTERVAL_MS`, five seconds, has passed since the last set.
//! - The level is within `max_step_per_minute_bps` of every level that applied at any time in the last minute.
//! - The level is within `max_step_per_hour_bps` of every level that applied at any time in the last hour.
//!
//! The first set for an underlying is checked against the floor and the ceiling alone. When the floor or the ceiling
//! has moved past a level that applied, the step rules read that level as the nearer of the two limits.
//!
//! A level prices a listed binary for the `staleness_ms` of the model that the binary's series froze at its listing
//! (`Engine::binary_quote`). Once the level is stale under that model, the binary has no quote. A binary with no quote
//! does not trade. The engine lists a new ladder on the underlying only while the level is fresh under the current
//! parameters' `staleness_ms` (`list`). The frozen model's `staleness_ms` and the current parameters' `staleness_ms`
//! can differ after the parameters change.
//!
//! A binary's mark still follows the index while the level is stale, using the last level set. Its settlement also
//! goes on, because settlement reads only the index.
//!
//! This module sets the level and checks a set. It does not price or list binaries: `quote` prices them from the
//! level, and `list` lists the ladders.

use serde::{Deserialize, Serialize};

use super::VolLevel;
use crate::engine::Engine;
use crate::lodged::Lodged;
use crate::protocol::ProtocolVersion;
use crate::types::MarketId;

/// An operator's setting of the 30-day volatility level of `underlying`'s binaries, in bps of one (4500 is 45 vol
/// points).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct VolChange {
    pub underlying: MarketId,
    pub level_bps: i64,
}

impl Engine {
    /// Sets `underlying`'s volatility level at the sequenced time and reprices its binaries from its index.
    /// Error cases:
    /// - before `V107`, or while neither the parameters nor a listed series name binaries on `underlying`
    /// - a level outside the underlying's bounds, one set within five seconds of the last, or one that moves faster
    ///   than its steps allow over any minute or hour
    pub(crate) fn set_binary_vol(&mut self, change: &VolChange) -> Result<(), String> {
        if self.protocol_version < ProtocolVersion::V107 {
            return Err(format!("a binary volatility level needs protocol {:?}", ProtocolVersion::V107));
        }
        let terms = self.binary_model(change.underlying).ok_or("no binaries are named or listed on this underlying")?;
        let held = self.binaries.levels.get(&change.underlying).map(|level| &**level);
        let level = VolLevel::set(held, terms, change.level_bps, self.now)?;
        self.binaries.levels.insert(change.underlying, Lodged::new(level));
        self.mark_binaries(change.underlying);
        Ok(())
    }
}
