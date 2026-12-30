//! The operator's `SetBinaryVol`.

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
